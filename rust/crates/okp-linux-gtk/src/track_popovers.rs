use super::*;
use okp_core::hand_picked_tracks::TrackSlot;
use std::collections::HashMap;

pub(crate) const SPEED_POPOVER_WIDTH: i32 = 120;
pub(crate) const SUBTITLE_POPOVER_WIDTH: i32 = 262;
pub(crate) const AUDIO_POPOVER_WIDTH: i32 = 248;
pub(crate) const COMMAND_POPOVER_WIDTH: i32 =
    player_commands::PLAYER_COMMAND_SURFACE_PREFERRED_WIDTH;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlayerPopoverKind {
    Speed,
    Subtitles,
    Audio,
    More,
    AdvancedCommands,
}

impl PlayerPopoverKind {
    pub(crate) const fn width(self) -> i32 {
        match self {
            Self::Speed => SPEED_POPOVER_WIDTH,
            Self::Subtitles => SUBTITLE_POPOVER_WIDTH,
            Self::Audio => AUDIO_POPOVER_WIDTH,
            Self::More | Self::AdvancedCommands => COMMAND_POPOVER_WIDTH,
        }
    }

    pub(crate) const fn css_class(self) -> &'static str {
        match self {
            Self::Speed => "okp-speed-popover",
            Self::Subtitles => "okp-subtitle-popover",
            Self::Audio => "okp-audio-popover",
            Self::More | Self::AdvancedCommands => "okp-command-popover",
        }
    }
}

pub(crate) fn populate_subtitle_popover(
    popover: &gtk::Popover,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    let content = track_popover_content(PlayerPopoverKind::Subtitles, Some("Subtitles"));
    let (tracks, secondary_subtitle_id) = preview_tracks(TrackKind::Subtitle)
        .map(|tracks| (tracks, None))
        .unwrap_or_else(|| read_tracks_and_secondary_subtitle(&state));
    let tracks = tracks
        .into_iter()
        .filter(|track| track.kind == TrackKind::Subtitle)
        .collect::<Vec<_>>();
    // mpv reports `selected` for the secondary caption too, so the primary
    // "Off" state and the primary checkmark must exclude the secondary track —
    // otherwise a secondary-only file reads as though a primary were active and
    // the secondary shows a stray check in the primary list. The rule is shared
    // with the Windows shell and lives in okp-core (freeze-boundary).
    let has_primary = okp_core::subtitle_tracks::has_primary_subtitle(
        tracks.iter().map(|track| (track.id, track.selected)),
        secondary_subtitle_id,
    );
    let preset_applicability =
        primary_subtitle_preset_applicability(&tracks, secondary_subtitle_id);

    let off_button = track_button("Off", !has_primary);
    let off_state = Rc::clone(&state);
    let off_popover = popover.clone();
    off_button.connect_clicked(move |_| {
        crate::file_choices::pick_track(&off_state, TrackSlot::Subtitle, None);
        off_popover.popdown();
    });
    content.append(&off_button);

    for (track, label) in tracks
        .iter()
        .zip(track_labels(&tracks, &served_labels(&state, &tracks)))
    {
        let selected = okp_core::subtitle_tracks::is_primary_subtitle(
            track.id,
            track.selected,
            secondary_subtitle_id,
        );
        let button = track_button(&label, selected);
        let track_state = Rc::clone(&state);
        let track_popover = popover.clone();
        let track_id = track.id;
        button.connect_clicked(move |_| {
            crate::file_choices::pick_track(&track_state, TrackSlot::Subtitle, Some(track_id));
            track_popover.popdown();
        });
        content.append(&button);
    }
    crate::youtube_captions::append_rows(&content, popover, &tracks, &state, &status_toast);

    content.append(&divider());
    let media_available = has_loaded_media(&state);
    let add_button = subtitle_action_button("Add subtitle file…", SubtitleActionIcon::Add);
    add_button.set_sensitive(media_available);
    add_button.set_tooltip_text(Some(if media_available {
        "Add a local external subtitle file"
    } else {
        "Open media before adding a subtitle file"
    }));
    let add_parent = parent.clone();
    let add_state = Rc::clone(&state);
    let add_popover = popover.clone();
    add_button.connect_clicked(move |_| {
        add_popover.popdown();
        open_subtitle_dialog(&add_parent, Rc::clone(&add_state));
    });
    content.append(&add_button);

    let current_file = state.borrow().current_file.clone();
    let search_source =
        selected_subtitle_search_source(&tracks, secondary_subtitle_id, current_file.as_deref());
    let search_button =
        subtitle_action_button("Search current subtitle…", SubtitleActionIcon::Search);
    search_button.set_sensitive(matches!(search_source, SubtitleSearchSource::Available(_)));
    search_button.set_tooltip_text(Some(search_source.message()));
    let search_parent = parent.clone();
    let search_state = Rc::clone(&state);
    let search_toast = Rc::clone(&status_toast);
    let search_popover = popover.clone();
    search_button.connect_clicked(move |_| {
        search_popover.popdown();
        open_subtitle_search_dialog(
            &search_parent,
            Rc::clone(&search_state),
            Rc::clone(&search_toast),
        );
    });
    content.append(&search_button);
    if !matches!(search_source, SubtitleSearchSource::Available(_)) {
        content.append(&empty_track_label(search_source.message()));
    }

    append_scribe_subtitle_rows(&content, popover, parent, &state, &status_toast);
    let online_state = online_subtitles::OnlineSubtitleSearchContext::reserved(
        state.borrow().private_session,
        media_available,
    )
    .state();
    content.append(&online_subtitle_button(online_state));
    content.append(&divider());
    content.append(&compact_subtitle_delay_row(&state));
    content.append(&compact_subtitle_size_row(
        read_subtitle_adjustments(&state).1,
        &state,
    ));
    content.append(&subtitle_preset_status_label(preset_applicability));
    content.append(&compact_subtitle_style_row(&state, preset_applicability));
    let footer = gtk::Label::new(Some("More in Settings → Subtitles"));
    footer.add_css_class("okp-quick-preference-footer");
    footer.set_xalign(0.0);
    content.append(&footer);

    set_track_popover_child(popover, PlayerPopoverKind::Subtitles, content);
}

pub(crate) fn populate_audio_popover(popover: &gtk::Popover, state: Rc<RefCell<PlayerState>>) {
    let content = track_popover_content(PlayerPopoverKind::Audio, Some("Audio"));
    let tracks = preview_tracks(TrackKind::Audio)
        .unwrap_or_else(|| read_tracks(&state))
        .into_iter()
        .filter(|track| track.kind == TrackKind::Audio)
        .collect::<Vec<_>>();

    if tracks.is_empty() {
        content.append(&empty_track_label("No audio tracks"));
    } else {
        for track in tracks {
            let (name, detail) = okp_core::track_label::audio_track_parts(
                track.id,
                track.title.as_deref(),
                track.lang.as_deref(),
                track.audio_channels.as_deref(),
                track.codec.as_deref(),
            );
            let button = audio_track_button(&name, &detail, track.selected);
            let track_state = Rc::clone(&state);
            let track_popover = popover.clone();
            let track_id = track.id;
            button.connect_clicked(move |_| {
                crate::file_choices::pick_track(&track_state, TrackSlot::Audio, Some(track_id));
                track_popover.popdown();
            });
            content.append(&button);
        }
    }

    set_track_popover_child(popover, PlayerPopoverKind::Audio, content);
}

pub(crate) fn populate_speed_popover(popover: &gtk::Popover, state: Rc<RefCell<PlayerState>>) {
    let content = track_popover_content(PlayerPopoverKind::Speed, Some("Speed"));
    let current_speed = read_playback_speed(&state);

    for speed in SPEED_PRESETS {
        let button = track_button(&format_speed(speed), speed_matches(current_speed, speed));
        let speed_state = Rc::clone(&state);
        let speed_popover = popover.clone();
        button.connect_clicked(move |_| {
            set_playback_speed_from_ui(&speed_state, speed);
            speed_popover.popdown();
        });
        content.append(&button);
    }

    set_track_popover_child(popover, PlayerPopoverKind::Speed, content);
}

/// Existing OSC controls reused by the canonical command dispatcher so both
/// command surfaces invoke the exact same handlers as their direct controls.
#[derive(Clone)]
pub(crate) struct PlayerCommandReach {
    pub(crate) play: gtk::Button,
    pub(crate) screenshot: gtk::Button,
    pub(crate) fullscreen: gtk::Button,
    pub(crate) chapters: gtk::Button,
    pub(crate) window_bounds: Rc<RefCell<Option<PlayerWindowBounds>>>,
}

pub(crate) fn populate_command_popover(
    popover: &gtk::Popover,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    reach: &PlayerCommandReach,
    surface: PlayerCommandSurface,
) {
    crate::controls::sync_popover_theme(popover);
    if idle_theme_is_high_contrast() {
        popover.add_css_class("is-high-contrast");
    } else {
        popover.remove_css_class("is-high-contrast");
    }
    let commands = resolved_player_commands(surface, parent, &state);
    let content = searchable_player_command_content(
        popover,
        parent,
        state,
        status_toast,
        reach,
        surface,
        commands,
    );
    set_player_command_popover_child(popover, parent, &reach.window_bounds, surface, content);
}

pub(crate) fn resolved_player_commands(
    surface: PlayerCommandSurface,
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
) -> Vec<ResolvedPlayerCommand> {
    let (mut context, bindings) = {
        let state = state.borrow();
        let bindings = resolved_shortcut_bindings(&state.settings).unwrap_or_else(|error| {
            eprintln!(
                "Ignoring custom keybindings at line {}: {}",
                error.line, error.message
            );
            shortcuts::default_bindings()
        });
        (
            PlayerCommandContext {
                has_media: has_loaded_media_state(&state),
                clip_export_available: true,
                has_local_media: state.current_file.is_some(),
                has_online_media: matches!(
                    current_history_source(&state),
                    Some(PlaylistItem::Url(_))
                ),
                has_youtube_video: current_youtube_page(&state).is_some(),
                has_video_geometry: state.current_video_dimensions.is_some(),
                playlist_count: state.playlist.list().len(),
                repeat_mode: state.playlist.list().repeat(),
                shuffle_enabled: state.playlist.list().shuffle(),
                auto_advance_enabled: state.playlist.list().auto_advance(),
                private_session: state.private_session,
                ab_loop_active: state.ab_loop.is_active(),
                compact_mode: window_compact_mode_active(parent),
                fullscreen: parent.is_fullscreen(),
                video_geometry: state.video_transform,
            },
            bindings,
        )
    };
    if env::var_os("OKP_PLAYER_POPOVER_PREVIEW_STATE")
        .is_some_and(|state| state.eq_ignore_ascii_case("more-disabled"))
    {
        context.has_media = false;
        context.has_local_media = false;
        context.has_video_geometry = false;
        context.playlist_count = 0;
    }

    player_commands::resolve_player_commands(surface, context, |action| {
        let labels = shortcuts::chords_for_action(&bindings, action)
            .into_iter()
            .map(|chord| chord.label())
            .collect::<Vec<_>>();
        (!labels.is_empty()).then(|| labels.join(" / "))
    })
}

/// Shared command-menu search field. Uses a plain `GtkEntry` with a deliberate
/// primary icon instead of `GtkSearchEntry`, so the icon inset, placeholder
/// offset, and focus ring are fully governed by the OK Player CSS tokens.
fn player_command_search_entry() -> gtk::Entry {
    let search = gtk::Entry::new();
    search.add_css_class("okp-command-search");
    search.set_placeholder_text(Some("Search commands"));
    gtk::prelude::EntryExt::set_icon_from_icon_name(
        &search,
        gtk::EntryIconPosition::Primary,
        Some("okp-system-search-symbolic"),
    );
    search.set_icon_tooltip_text(gtk::EntryIconPosition::Primary, Some("Search"));
    search.set_accessible_role(gtk::AccessibleRole::SearchBox);
    search
}

fn searchable_player_command_content(
    popover: &gtk::Popover,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    reach: &PlayerCommandReach,
    surface: PlayerCommandSurface,
    commands: Vec<ResolvedPlayerCommand>,
) -> gtk::Box {
    let shell = gtk::Box::new(gtk::Orientation::Vertical, 0);
    shell.add_css_class("okp-command-surface");

    let search = player_command_search_entry();
    shell.append(&search);

    let rows_host = gtk::Box::new(gtk::Orientation::Vertical, 2);
    rows_host.add_css_class("okp-command-results");
    let focus_rows = Rc::new(RefCell::new(Vec::<gtk::Button>::new()));
    let menu_page = Rc::new(Cell::new(None::<PlayerCommandMenuPage>));

    let render = {
        let rows_host = rows_host.clone();
        let search = search.clone();
        let commands = Rc::new(commands);
        let focus_rows = Rc::clone(&focus_rows);
        let menu_page = Rc::clone(&menu_page);
        let popover = popover.clone();
        let parent = parent.clone();
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        let reach = reach.clone();
        Rc::new(move |query: &str| {
            render_player_command_rows(
                &rows_host,
                &search,
                &commands,
                query,
                &focus_rows,
                &menu_page,
                &popover,
                &parent,
                Rc::clone(&state),
                Rc::clone(&status_toast),
                &reach,
                surface,
            );
        })
    };

    let render_changed = Rc::clone(&render);
    search.connect_changed(move |entry| render_changed(entry.text().as_str()));
    render("");
    if let Ok(query) = env::var("OKP_COMMAND_SEARCH_QUERY") {
        search.set_text(&query);
    }

    let activate_rows = Rc::clone(&focus_rows);
    search.connect_activate(move |_| {
        if let Some(button) = activate_rows
            .borrow()
            .iter()
            .find(|button| button.is_sensitive())
        {
            button.emit_clicked();
        }
    });

    let key_rows = Rc::clone(&focus_rows);
    let key_popover = popover.clone();
    let key_search = search.clone();
    let key_menu_page = Rc::clone(&menu_page);
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(move |_, key, _, _| match key {
        gdk::Key::Escape => {
            if !key_search.text().is_empty() {
                key_search.set_text("");
                key_search.grab_focus();
            } else if key_menu_page.get().is_some() {
                key_menu_page.set(None);
                key_search.emit_by_name::<()>("changed", &[]);
                key_search.grab_focus();
            } else {
                key_popover.popdown();
            }
            glib::Propagation::Stop
        }
        gdk::Key::Down if key_search.has_focus() => {
            if let Some(button) = key_rows
                .borrow()
                .iter()
                .find(|button| button.is_sensitive())
            {
                button.grab_focus();
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        }
        _ => glib::Propagation::Proceed,
    });
    shell.add_controller(keys);

    // Take the keys as the palette opens. An idle callback runs late behind a busy video, or
    // after the palette closed again: typed text reached the player shortcuts, and the hidden
    // field then kept every later key.
    search.connect_map(|entry| {
        entry.grab_focus();
    });

    shell.append(&rows_host);
    shell
}

/// The choice of AV1 for the open video, if it has one that `query` finds.
fn append_av1_row(
    rows_host: &gtk::Box,
    focus_rows: &Rc<RefCell<Vec<gtk::Button>>>,
    query: &str,
    popover: &gtk::Popover,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) {
    let Some((label, on)) = crate::av1_choice::found(&state.borrow(), query) else {
        return;
    };
    let button = command_row_button(&label, true, on, None);
    let (popover, state) = (popover.clone(), Rc::clone(state));
    let status_toast = Rc::clone(status_toast);
    button.connect_clicked(move |_| {
        popover.popdown();
        crate::av1_choice::toggle(&state, &status_toast);
    });
    rows_host.append(&button);
    focus_rows.borrow_mut().push(button);
}

#[allow(clippy::too_many_arguments)]
fn render_player_command_rows(
    rows_host: &gtk::Box,
    search: &gtk::Entry,
    commands: &[ResolvedPlayerCommand],
    query: &str,
    focus_rows: &Rc<RefCell<Vec<gtk::Button>>>,
    menu_page: &Rc<Cell<Option<PlayerCommandMenuPage>>>,
    popover: &gtk::Popover,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    reach: &PlayerCommandReach,
    surface: PlayerCommandSurface,
) {
    while let Some(child) = rows_host.first_child() {
        rows_host.remove(&child);
    }
    focus_rows.borrow_mut().clear();

    if query.trim().is_empty() {
        if let Some(page) = menu_page.get() {
            let back = player_command_back_button(page);
            let back_page = Rc::clone(menu_page);
            let back_search = search.clone();
            back.connect_clicked(move |_| {
                back_page.set(None);
                back_search.emit_by_name::<()>("changed", &[]);
                back_search.grab_focus();
            });
            rows_host.append(&back);
            focus_rows.borrow_mut().push(back);

            for id in page.commands() {
                let command = resolved_player_command(commands, *id);
                append_player_command_button(
                    rows_host,
                    focus_rows,
                    command,
                    popover,
                    parent,
                    Rc::clone(&state),
                    Rc::clone(&status_toast),
                    reach,
                    surface,
                );
            }
            if page == PlayerCommandMenuPage::Video {
                append_av1_row(rows_host, focus_rows, "", popover, &state, &status_toast);
            }
            if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                eprintln!(
                    "interaction: player-command-page surface={surface:?} page={page:?} commands={}",
                    page.commands().len()
                );
            }
        } else {
            for entry in player_commands::PLAYER_COMMAND_MENU_TOP_LEVEL {
                match entry {
                    PlayerCommandMenuEntry::Command(id) => {
                        let mut command = resolved_player_command(commands, *id).clone();
                        command.label = player_commands::player_command_menu_top_level_label(*id)
                            .expect("top-level command must have a curated label")
                            .to_owned();
                        append_player_command_button(
                            rows_host,
                            focus_rows,
                            &command,
                            popover,
                            parent,
                            Rc::clone(&state),
                            Rc::clone(&status_toast),
                            reach,
                            surface,
                        );
                    }
                    PlayerCommandMenuEntry::Submenu(page) => {
                        let button = player_command_submenu_button(*page);
                        let next_page = Rc::clone(menu_page);
                        let next_search = search.clone();
                        let page = *page;
                        button.connect_clicked(move |_| {
                            next_page.set(Some(page));
                            next_search.emit_by_name::<()>("changed", &[]);
                            next_search.grab_focus();
                        });
                        rows_host.append(&button);
                        focus_rows.borrow_mut().push(button);
                    }
                    PlayerCommandMenuEntry::Separator => {
                        let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
                        separator.add_css_class("okp-command-separator");
                        rows_host.append(&separator);
                    }
                }
            }
            if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                eprintln!(
                    "interaction: player-command-home surface={surface:?} core-actions=8 submenus=4 close-media-top-level=true"
                );
            }
        }
    } else {
        let filtered = player_commands::filter_player_commands(commands, query);
        let av1 = crate::av1_choice::found(&state.borrow(), query).is_some();
        if filtered.is_empty() && !av1 {
            let empty = gtk::Box::new(gtk::Orientation::Vertical, 4);
            empty.add_css_class("okp-command-no-results");
            let title = gtk::Label::new(Some("No commands found"));
            title.add_css_class("okp-command-no-results-title");
            let hint = gtk::Label::new(Some("Try a command name or related term."));
            hint.add_css_class("okp-command-no-results-hint");
            empty.append(&title);
            empty.append(&hint);
            rows_host.append(&empty);
            return;
        }

        let mut current_group = None;
        for command in filtered {
            if current_group != Some(command.group) {
                current_group = Some(command.group);
                rows_host.append(&player_command_group_title(command.group));
            }
            append_player_command_button(
                rows_host,
                focus_rows,
                &command,
                popover,
                parent,
                Rc::clone(&state),
                Rc::clone(&status_toast),
                reach,
                surface,
            );
        }
        // Last, so that Enter after a short query does not change the picture.
        append_av1_row(rows_host, focus_rows, query, popover, &state, &status_toast);
    }

    let row_snapshot = focus_rows.borrow().clone();
    for (index, button) in row_snapshot.iter().enumerate() {
        let navigation_rows = Rc::clone(focus_rows);
        let navigation_search = search.clone();
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |_, key, _, _| {
            let rows = navigation_rows.borrow();
            let target = match key {
                gdk::Key::Down => rows
                    .iter()
                    .skip(index + 1)
                    .find(|button| button.is_sensitive())
                    .cloned(),
                gdk::Key::Up => rows[..index]
                    .iter()
                    .rev()
                    .find(|button| button.is_sensitive())
                    .cloned(),
                _ => return glib::Propagation::Proceed,
            };
            if let Some(target) = target {
                target.grab_focus();
            } else if key == gdk::Key::Up {
                navigation_search.grab_focus();
            }
            glib::Propagation::Stop
        });
        button.add_controller(keys);
    }
}

fn resolved_player_command(
    commands: &[ResolvedPlayerCommand],
    id: PlayerCommandId,
) -> &ResolvedPlayerCommand {
    commands
        .iter()
        .find(|command| command.id == id)
        .expect("curated menu command must exist in the registry")
}

#[allow(clippy::too_many_arguments)]
fn append_player_command_button(
    rows_host: &gtk::Box,
    focus_rows: &Rc<RefCell<Vec<gtk::Button>>>,
    command: &ResolvedPlayerCommand,
    popover: &gtk::Popover,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    reach: &PlayerCommandReach,
    surface: PlayerCommandSurface,
) {
    let button = player_command_button(command);
    let activate_popover = popover.clone();
    let activate_parent = parent.clone();
    let activate_reach = reach.clone();
    let id = command.id;
    button.connect_clicked(move |_| {
        player_commands::dispatch_player_command(surface, id, |id| {
            dispatch_player_command_action(
                id,
                &activate_popover,
                &activate_parent,
                &state,
                &status_toast,
                &activate_reach,
            );
        });
    });
    rows_host.append(&button);
    focus_rows.borrow_mut().push(button);
}

fn player_command_submenu_button(page: PlayerCommandMenuPage) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-command-row");
    button.add_css_class("okp-command-submenu-row");

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let spacer = selection_check_icon();
    spacer.set_opacity(0.0);
    row.append(&spacer);
    let label = gtk::Label::new(Some(page.label()));
    label.add_css_class("okp-command-row-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    row.append(&label);
    let arrow = gtk::Image::from_icon_name("okp-go-next-symbolic");
    arrow.add_css_class("okp-command-submenu-arrow");
    row.append(&arrow);

    button.set_child(Some(&row));
    button.update_property(&[gtk::accessible::Property::Label(page.label())]);
    button
}

fn player_command_back_button(page: PlayerCommandMenuPage) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-command-row");
    button.add_css_class("okp-command-back-row");

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.append(&gtk::Image::from_icon_name("okp-go-previous-symbolic"));
    let label = gtk::Label::new(Some(page.label()));
    label.add_css_class("okp-command-row-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    row.append(&label);
    button.set_child(Some(&row));
    button.update_property(&[gtk::accessible::Property::Label(&format!(
        "Back from {}",
        page.label()
    ))]);
    button
}

fn player_command_group_title(group: PlayerCommandGroup) -> gtk::Label {
    let label = gtk::Label::new(Some(group.label()));
    label.add_css_class("okp-command-group-title");
    label.set_xalign(0.0);
    label
}

fn player_command_button(command: &ResolvedPlayerCommand) -> gtk::Button {
    command_row_button(
        &command.label,
        command.enabled,
        command.checked,
        command.shortcut.as_deref(),
    )
}

fn command_row_button(
    text: &str,
    enabled: bool,
    checked: bool,
    shortcut: Option<&str>,
) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-command-row");
    button.set_sensitive(enabled);
    if checked {
        button.add_css_class("is-selected");
    }

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let check = selection_check_icon();
    check.set_opacity(if checked { 1.0 } else { 0.0 });
    row.append(&check);

    let label = gtk::Label::new(Some(text));
    label.add_css_class("okp-command-row-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(pango::EllipsizeMode::End);
    row.append(&label);

    if let Some(shortcut) = shortcut {
        let shortcut = gtk::Label::new(Some(shortcut));
        shortcut.add_css_class("okp-command-shortcut");
        shortcut.set_xalign(1.0);
        row.append(&shortcut);
    }

    button.set_child(Some(&row));
    button.update_property(&[gtk::accessible::Property::Label(text)]);
    button
}

fn set_player_command_popover_child(
    popover: &gtk::Popover,
    parent: &gtk::ApplicationWindow,
    reported_bounds: &Rc<RefCell<Option<PlayerWindowBounds>>>,
    surface: PlayerCommandSurface,
    content: gtk::Box,
) {
    let work_area = current_player_work_area(parent, reported_bounds).or_else(|| {
        parent.surface().and_then(|surface| {
            let monitor = surface.display().monitor_at_surface(&surface)?;
            let geometry = monitor.geometry();
            Some(window_fit::WindowRect {
                x: geometry.x(),
                y: geometry.y(),
                width: geometry.width(),
                height: geometry.height(),
            })
        })
    });
    let size = work_area
        .map(|area| player_commands::player_command_surface_size(area.width, area.height))
        .unwrap_or(window_fit::WindowSize {
            width: COMMAND_POPOVER_WIDTH,
            height: 520,
        });

    let height = size.height;
    content.set_width_request(size.width);
    let scroll = gtk::ScrolledWindow::new();
    scroll.add_css_class("okp-command-scroll");
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_min_content_width(size.width);
    scroll.set_max_content_width(size.width);
    scroll.set_max_content_height((height - 50).max(1));
    scroll.set_propagate_natural_height(true);

    let shell = content;
    let rows = shell
        .last_child()
        .expect("command shell always contains the results host");
    shell.remove(&rows);
    scroll.set_child(Some(&rows));
    shell.append(&scroll);

    scroll.connect_map(move |mapped_scroll| {
        let fit_scroll = mapped_scroll.clone();
        glib::timeout_add_local_once(Duration::from_millis(50), move || {
            let adjustment = fit_scroll.vadjustment();
            let scrolling = adjustment.upper() > adjustment.page_size() + 0.5;
            if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
                eprintln!(
                    "interaction: player-command-menu-fit surface={surface:?} viewport-height={:.0} content-height={:.0} scrolling={scrolling} close-media-top-level=true",
                    adjustment.page_size(),
                    adjustment.upper(),
                );
            }
            if env::var_os("OKP_ASSERT_COMMAND_MENU_FIT").is_some() && scrolling {
                eprintln!(
                    "interaction: player-command-menu-fit-assertion=fail surface={surface:?}"
                );
            }
        });
    });
    popover.set_child(Some(&shell));
}

pub(crate) fn dispatch_player_command_action(
    id: PlayerCommandId,
    popover: &gtk::Popover,
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
    reach: &PlayerCommandReach,
) {
    use PlayerCommandId as Id;

    if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
        eprintln!("interaction: player-command={}", id.id());
    }

    if let Some(action) = player_commands::geometry_action(id) {
        popover.popdown();
        apply_video_geometry_action(state, action, status_toast);
        return;
    }

    match id {
        Id::PlayPause => {
            popover.popdown();
            reach.play.emit_clicked();
        }
        Id::GoToTime => {
            popover.popdown();
            open_go_to_time_dialog(parent, Rc::clone(state), Rc::clone(status_toast));
        }
        Id::CopyCurrentTime => {
            popover.popdown();
            copy_current_time(state, status_toast);
        }
        Id::AddBookmark => {
            popover.popdown();
            add_bookmark_at_position(state, status_toast);
        }
        Id::AbLoop => {
            popover.popdown();
            toggle_ab_loop(state, status_toast);
        }
        Id::RepeatMode => {
            popover.popdown();
            cycle_repeat_mode(state, status_toast);
        }
        Id::Shuffle => {
            popover.popdown();
            toggle_shuffle(state, status_toast);
        }
        Id::AutoAdvance => {
            popover.popdown();
            toggle_auto_advance(state, status_toast);
        }
        Id::PlaybackSpeed => populate_speed_popover(popover, Rc::clone(state)),
        Id::Subtitles => {
            populate_subtitle_popover(popover, parent, Rc::clone(state), Rc::clone(status_toast));
        }
        Id::AudioTrack => populate_audio_popover(popover, Rc::clone(state)),
        Id::ChaptersUpNext => {
            popover.popdown();
            reach.chapters.emit_clicked();
        }
        Id::FitWindowToMedia => {
            popover.popdown();
            fit_player_window_to_current_media(parent, state, &reach.window_bounds, status_toast);
        }
        Id::MiniPlayer => {
            popover.popdown();
            toggle_compact_mode(parent);
        }
        Id::Fullscreen => {
            popover.popdown();
            reach.fullscreen.emit_clicked();
        }
        Id::OpenFile => {
            popover.popdown();
            open_media_dialog(parent, Rc::clone(state), Rc::clone(status_toast));
        }
        Id::OpenUrl => {
            popover.popdown();
            open_url_dialog(parent, Rc::clone(state));
        }
        Id::OpenFolder => {
            popover.popdown();
            open_folder_dialog(parent, Rc::clone(state), Rc::clone(status_toast));
        }
        Id::OpenPlaylist => {
            popover.popdown();
            open_playlist_dialog(parent, Rc::clone(state), Rc::clone(status_toast));
        }
        Id::AddToQueue => {
            popover.popdown();
            open_queue_media_dialog(
                parent,
                Rc::clone(state),
                Rc::clone(status_toast),
                QueueInsertMode::Append,
            );
        }
        Id::PlayNext => {
            popover.popdown();
            open_queue_media_dialog(
                parent,
                Rc::clone(state),
                Rc::clone(status_toast),
                QueueInsertMode::PlayNext,
            );
        }
        Id::SavePlaylist => {
            popover.popdown();
            save_playlist_dialog(parent, Rc::clone(state), Rc::clone(status_toast));
        }
        Id::CloseMedia => {
            popover.popdown();
            close_current_media(state, status_toast);
        }
        Id::MediaInfo => {
            popover.popdown();
            open_media_info_window(parent, state, Rc::clone(status_toast));
        }
        Id::OpenFileLocation => {
            popover.popdown();
            open_current_file_location(state, status_toast);
        }
        Id::SaveVideo => {
            popover.popdown();
            let source = current_history_source(&state.borrow());
            if let Some(PlaylistItem::Url(url)) = source {
                start_save_video(parent, Rc::clone(state), Rc::clone(status_toast), url, None);
            } else {
                status_toast.show("Save video is available for online sources");
            }
        }
        Id::SendToScribe => {
            popover.popdown();
            open_scribe_send(parent, state, status_toast);
        }
        Id::SaveFrame => {
            popover.popdown();
            reach.screenshot.emit_clicked();
        }
        Id::SaveFrameWithSubtitles => {
            popover.popdown();
            save_screenshot(state, status_toast, true);
        }
        Id::CopyFrame => {
            popover.popdown();
            copy_frame_to_clipboard(state, status_toast);
        }
        Id::ExportClip => {
            popover.popdown();
            open_clip_export_dialog(parent, Rc::clone(state), Rc::clone(status_toast));
        }
        Id::PrivateSession => {
            popover.popdown();
            toggle_private_session(state, status_toast);
        }
        Id::ClearHistory => {
            popover.popdown();
            open_clear_history_dialog(parent, Rc::clone(state), Rc::clone(status_toast));
        }
        Id::SendFeedback => {
            popover.popdown();
            crate::feedback::open(parent, state);
        }
        Id::OpenSettings => {
            popover.popdown();
            open_settings_window(parent, Rc::clone(state), Rc::clone(status_toast));
        }
        Id::AspectAuto
        | Id::AspectWide
        | Id::AspectStandard
        | Id::AspectCinema
        | Id::ZoomIn
        | Id::ZoomOut
        | Id::PanLeft
        | Id::PanRight
        | Id::PanUp
        | Id::PanDown
        | Id::CenterImage
        | Id::RotateClockwise
        | Id::FillScreen
        | Id::Deinterlace
        | Id::ResetVideo => unreachable!("video geometry commands dispatch above"),
    }
}

pub(crate) fn track_popover_content(kind: PlayerPopoverKind, title: Option<&str>) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 2);
    content.add_css_class("okp-track-popover-content");
    content.add_css_class(kind.css_class());
    content.set_width_request(kind.width());

    if let Some(title) = title {
        content.append(&track_section_title(title));
    }
    content
}

pub(crate) fn set_track_popover_child(
    popover: &gtk::Popover,
    kind: PlayerPopoverKind,
    content: gtk::Box,
) {
    let scroll = gtk::ScrolledWindow::new();
    scroll.add_css_class("okp-track-popover-scroll");
    scroll.add_css_class(kind.css_class());
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_min_content_width(kind.width());
    scroll.set_max_content_width(kind.width());
    scroll.set_max_content_height(520);
    scroll.set_propagate_natural_height(true);
    scroll.set_child(Some(&content));
    popover.set_child(Some(&scroll));
}

pub(crate) fn track_section_title(title: &str) -> gtk::Label {
    let title = gtk::Label::new(Some(title));
    title.add_css_class("okp-track-popover-title");
    title.set_xalign(0.0);
    title
}

/// An "eyebrow" header for a group inside a popover (e.g. Secondary, Output
/// Device, Screenshot) — dimmer and smaller than the popover title so the
/// primary heading stays dominant and the sections read as a clear hierarchy.
pub(crate) fn append_scribe_subtitle_rows(
    content: &gtk::Box,
    popover: &gtk::Popover,
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) {
    if current_youtube_page(&state.borrow()).is_some() {
        content.append(&scribe_send_button(popover, parent, state, status_toast));
        return;
    }
    let presentation = scribe_subtitle_presentation(&state.borrow());
    let generate_button = scribe_subtitle_button(&presentation);
    let generate_popover = popover.clone();
    let generate_parent = parent.clone();
    let generate_state = Rc::clone(state);
    let generate_toast = Rc::clone(status_toast);
    generate_button.connect_clicked(move |_| {
        match begin_scribe_subtitle_generation(&generate_state) {
            Ok(()) => generate_toast.show("Subtitle generation queued"),
            Err(error) => generate_toast.show(error.message()),
        }
        populate_subtitle_popover(
            &generate_popover,
            &generate_parent,
            Rc::clone(&generate_state),
            Rc::clone(&generate_toast),
        );
    });
    content.append(&generate_button);

    if presentation.can_cancel {
        let cancel_button = subtitle_action_button("Cancel generation", SubtitleActionIcon::Cancel);
        cancel_button.set_tooltip_text(Some("Cancel the active Scribe subtitle job"));
        let cancel_popover = popover.clone();
        let cancel_parent = parent.clone();
        let cancel_state = Rc::clone(state);
        let cancel_toast = Rc::clone(status_toast);
        cancel_button.connect_clicked(move |_| {
            if cancel_scribe_subtitle_generation(&cancel_state) {
                cancel_toast.show("Subtitle generation canceled");
            }
            populate_subtitle_popover(
                &cancel_popover,
                &cancel_parent,
                Rc::clone(&cancel_state),
                Rc::clone(&cancel_toast),
            );
        });
        content.append(&cancel_button);
    }
}

/// The Subtitles row of a YouTube video, in the place of the local-file reservation.
fn scribe_send_button(
    popover: &gtk::Popover,
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-track-row");
    button.add_css_class("okp-scribe-row");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.append(&scribe_icon());
    let label = gtk::Label::new(Some("Send to Scribe…"));
    label.add_css_class("okp-track-row-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    row.append(&label);
    button.set_child(Some(&row));
    let private = state.borrow().private_session;
    button.set_sensitive(!private);
    button.set_tooltip_text(Some(if private {
        "Nothing is sent to Scribe in a private session"
    } else {
        "Transcribe this video with your Scribe server"
    }));
    let popover = popover.clone();
    let parent = parent.clone();
    let state = Rc::clone(state);
    let status_toast = Rc::clone(status_toast);
    button.connect_clicked(move |_| {
        popover.popdown();
        open_scribe_send(&parent, &state, &status_toast);
    });
    button
}

pub(crate) fn scribe_subtitle_context(
    state: &PlayerState,
) -> scribe_subtitles::ScribeSubtitleContext {
    scribe_subtitles::ScribeSubtitleContext {
        private_session: state.private_session,
        request: state
            .current_file
            .clone()
            .and_then(scribe_subtitles::ScribeSubtitleRequest::for_media_path),
    }
}

pub(crate) fn scribe_subtitle_presentation(
    state: &PlayerState,
) -> scribe_subtitles::ScribeSubtitlePresentation {
    state
        .scribe_subtitles
        .presentation(&scribe_subtitle_context(state))
}

pub(crate) fn begin_scribe_subtitle_generation(
    state: &Rc<RefCell<PlayerState>>,
) -> Result<(), scribe_subtitles::ScribeSubtitleBeginError> {
    let context = scribe_subtitle_context(&state.borrow());
    state
        .borrow_mut()
        .scribe_subtitles
        .begin(context)
        .map(|_| ())
}

pub(crate) fn cancel_scribe_subtitle_generation(state: &Rc<RefCell<PlayerState>>) -> bool {
    state.borrow_mut().scribe_subtitles.cancel()
}

pub(crate) fn scribe_subtitle_button(
    presentation: &scribe_subtitles::ScribeSubtitlePresentation,
) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-track-row");
    button.add_css_class("okp-scribe-row");
    button.set_sensitive(presentation.can_generate);
    button.set_tooltip_text(Some(&presentation.message));
    button.update_property(&[gtk::accessible::Property::Description(
        &presentation.message,
    )]);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    if presentation.show_progress {
        let spinner = gtk::Spinner::new();
        spinner.add_css_class("okp-scribe-spinner");
        spinner.start();
        row.append(&spinner);
    } else {
        row.append(&scribe_icon());
    }

    let label = gtk::Label::new(Some(&presentation.label));
    label.add_css_class("okp-track-row-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(pango::EllipsizeMode::End);
    row.append(&label);
    row.append(&subtitle_action_badge(&presentation.badge));
    button.set_child(Some(&row));
    button
}

pub(crate) fn online_subtitle_button(
    state: online_subtitles::OnlineSubtitleSearchState,
) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-track-row");
    button.add_css_class("okp-online-subtitle-row");
    // The reservation has no provider implementation and deliberately has no
    // click handler. Even a future preview state cannot make this build issue a
    // lookup until provider code is added behind the core policy gate.
    button.set_sensitive(false);
    button.set_tooltip_text(Some(state.message()));
    button.update_property(&[gtk::accessible::Property::Description(state.message())]);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.append(&subtitle_action_icon(SubtitleActionIcon::Search, true));

    let label = gtk::Label::new(Some("Find subtitles online…"));
    label.add_css_class("okp-track-row-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(pango::EllipsizeMode::End);
    row.append(&label);
    row.append(&subtitle_action_badge(state.badge()));
    button.set_child(Some(&row));
    button
}

#[derive(Clone, Copy)]
pub(crate) enum SubtitleActionIcon {
    Add,
    Search,
    Cancel,
}

pub(crate) fn subtitle_action_button(text: &str, kind: SubtitleActionIcon) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-track-row");
    button.add_css_class("okp-subtitle-action-row");

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.append(&subtitle_action_icon(kind, false));

    let label = gtk::Label::new(Some(text));
    label.add_css_class("okp-track-row-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(pango::EllipsizeMode::End);
    row.append(&label);
    button.set_child(Some(&row));
    button
}

pub(crate) fn subtitle_action_badge(text: &str) -> gtk::Label {
    let badge = gtk::Label::new(Some(text));
    badge.add_css_class("okp-subtitle-action-badge");
    badge.set_valign(gtk::Align::Center);
    badge
}

pub(crate) fn subtitle_action_icon(kind: SubtitleActionIcon, muted: bool) -> gtk::DrawingArea {
    let icon = gtk::DrawingArea::new();
    icon.add_css_class("okp-subtitle-action-icon");
    icon.set_content_width(16);
    icon.set_content_height(16);
    icon.set_draw_func(move |area, cr, width, height| {
        let width = f64::from(width);
        let height = f64::from(height);
        let color = area.color();
        let alpha = if muted { 0.42 } else { 0.90 };
        cr.set_source_rgba(
            f64::from(color.red()),
            f64::from(color.green()),
            f64::from(color.blue()),
            f64::from(color.alpha()) * alpha,
        );
        cr.set_line_width(1.45);
        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_join(cairo::LineJoin::Round);
        match kind {
            SubtitleActionIcon::Add => {
                cr.move_to(width * 0.24, height * 0.5);
                cr.line_to(width * 0.76, height * 0.5);
                cr.move_to(width * 0.5, height * 0.24);
                cr.line_to(width * 0.5, height * 0.76);
            }
            SubtitleActionIcon::Search => {
                cr.arc(
                    width * 0.44,
                    height * 0.44,
                    width * 0.27,
                    0.0,
                    std::f64::consts::TAU,
                );
                cr.move_to(width * 0.64, height * 0.64);
                cr.line_to(width * 0.84, height * 0.84);
            }
            SubtitleActionIcon::Cancel => {
                cr.move_to(width * 0.27, height * 0.27);
                cr.line_to(width * 0.73, height * 0.73);
                cr.move_to(width * 0.73, height * 0.27);
                cr.line_to(width * 0.27, height * 0.73);
            }
        }
        let _ = cr.stroke();
    });
    icon
}

pub(crate) fn compact_subtitle_delay_row(state: &Rc<RefCell<PlayerState>>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    row.add_css_class("okp-quick-delay-row");

    let label = gtk::Label::new(Some("Delay"));
    label.add_css_class("okp-quick-delay-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    row.append(&label);

    let value = gtk::Label::new(None);
    value.add_css_class("okp-quick-delay-value");
    value.set_width_chars(6);
    value.set_xalign(1.0);
    show_subtitle_delay_in(state, &value);
    row.append(&value);

    for (icon, tooltip, adjustment) in [
        (
            QuickControlIcon::Minus,
            "Move subtitles earlier by 50 ms",
            SubtitleAdjustment::Delay(-0.05),
        ),
        (
            QuickControlIcon::Reset,
            "Reset subtitle delay",
            SubtitleAdjustment::SetDelay(0.0),
        ),
        (
            QuickControlIcon::Plus,
            "Move subtitles later by 50 ms",
            SubtitleAdjustment::Delay(0.05),
        ),
    ] {
        let button = gtk::Button::new();
        button.add_css_class("okp-quick-delay-button");
        button.set_tooltip_text(Some(tooltip));
        button.set_child(Some(&quick_control_icon(icon)));
        let button_state = Rc::clone(state);
        button.connect_clicked(move |_| apply_subtitle_adjustment(&button_state, adjustment));
        row.append(&button);
    }

    row
}

pub(crate) fn compact_subtitle_size_row(scale: f64, state: &Rc<RefCell<PlayerState>>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    row.add_css_class("okp-quick-delay-row");

    let label = gtk::Label::new(Some("Size"));
    label.add_css_class("okp-quick-delay-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    row.append(&label);

    let value = gtk::Label::new(Some(&format_scale(scale)));
    value.add_css_class("okp-quick-delay-value");
    value.set_width_chars(5);
    value.set_xalign(1.0);
    row.append(&value);
    let projected_scale = Rc::new(Cell::new(scale));

    for (icon, tooltip, delta) in [
        (QuickControlIcon::Minus, "Make subtitles smaller", -0.1),
        (QuickControlIcon::Reset, "Reset subtitle size", 0.0),
        (QuickControlIcon::Plus, "Make subtitles larger", 0.1),
    ] {
        let button = gtk::Button::new();
        button.add_css_class("okp-quick-delay-button");
        button.set_tooltip_text(Some(tooltip));
        button.set_child(Some(&quick_control_icon(icon)));
        let button_state = Rc::clone(state);
        let button_value = value.clone();
        let button_scale = Rc::clone(&projected_scale);
        button.connect_clicked(move |_| {
            let target = if delta == 0.0 {
                okp_core::subtitle_style::DEFAULT_SCALE
            } else {
                okp_core::subtitle_style::normalized_scale(Some(button_scale.get() + delta))
            };
            if set_current_subtitle_scale(&button_state, target) {
                button_scale.set(target);
                button_value.set_text(&format_scale(target));
            }
        });
        row.append(&button);
    }

    row
}

pub(crate) fn compact_subtitle_style_row(
    state: &Rc<RefCell<PlayerState>>,
    applicability: okp_core::subtitle_tracks::SubtitlePresetApplicability,
) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    row.add_css_class("okp-quick-style-row");

    let label = gtk::Label::new(Some("Style"));
    label.add_css_class("okp-quick-delay-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    row.append(&label);

    let current = state.borrow().settings.subtitle_style();
    let button_label = match applicability {
        okp_core::subtitle_tracks::SubtitlePresetApplicability::Applies(_) => {
            format!("{}  ›", subtitle_style_label(current.key))
        }
        okp_core::subtitle_tracks::SubtitlePresetApplicability::NativeStyle(_) => {
            "Native".to_owned()
        }
        okp_core::subtitle_tracks::SubtitlePresetApplicability::Unsupported(_)
        | okp_core::subtitle_tracks::SubtitlePresetApplicability::NoActiveTrack => {
            "Unavailable".to_owned()
        }
    };
    let button = gtk::Button::with_label(&button_label);
    button.add_css_class("okp-quick-style-button");
    button.set_sensitive(matches!(
        applicability,
        okp_core::subtitle_tracks::SubtitlePresetApplicability::Applies(_)
    ));
    button.set_tooltip_text(Some(&subtitle_preset_status_text(applicability)));
    let button_state = Rc::clone(state);
    let button_label = button.clone();
    button.connect_clicked(move |_| {
        let current = button_state.borrow().settings.subtitle_style();
        let next = okp_core::subtitle_style::next(current);
        if set_subtitle_style_setting(&button_state, next.key).is_ok() {
            button_label.set_label(&format!("{}  ›", subtitle_style_label(next.key)));
        }
    });
    row.append(&button);
    row
}

pub(crate) fn subtitle_preset_status_label(
    applicability: okp_core::subtitle_tracks::SubtitlePresetApplicability,
) -> gtk::Label {
    let label = gtk::Label::new(Some(&subtitle_preset_status_text(applicability)));
    label.add_css_class("okp-subtitle-preset-status");
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_max_width_chars(34);
    label
}

pub(crate) fn subtitle_preset_status_text(
    applicability: okp_core::subtitle_tracks::SubtitlePresetApplicability,
) -> String {
    use okp_core::subtitle_tracks::{SubtitlePresetApplicability, SubtitlePresetFormat};

    match applicability {
        SubtitlePresetApplicability::Applies(format) => format!(
            "OK Player preset applies to this {} track.",
            format.display_name()
        ),
        SubtitlePresetApplicability::NativeStyle(format) => format!(
            "{} native style; OK Player preset is not applied.",
            format.display_name()
        ),
        SubtitlePresetApplicability::Unsupported(SubtitlePresetFormat::Image) => {
            "Image subtitle; style presets are unavailable.".to_owned()
        }
        SubtitlePresetApplicability::Unsupported(_) => {
            "Style support is unavailable for this subtitle format.".to_owned()
        }
        SubtitlePresetApplicability::NoActiveTrack => {
            "Select a subtitle track to use style presets.".to_owned()
        }
    }
}

pub(crate) fn subtitle_style_label(key: &str) -> &'static str {
    match key {
        "Bold" => "Bold",
        "Classic" => "Classic",
        "Contrast" => "High contrast",
        _ => "Default",
    }
}

pub(crate) fn set_current_subtitle_scale(state: &Rc<RefCell<PlayerState>>, scale: f64) -> bool {
    if with_mpv(state, |mpv| mpv.set_subtitle_scale(scale)) {
        save_current_preferences_with_subtitle_scale(state, scale);
        true
    } else {
        false
    }
}

#[derive(Clone, Copy)]
pub(crate) enum QuickControlIcon {
    Minus,
    Reset,
    Plus,
}

pub(crate) fn quick_control_icon(kind: QuickControlIcon) -> gtk::DrawingArea {
    let icon = gtk::DrawingArea::new();
    icon.set_content_width(12);
    icon.set_content_height(12);
    icon.set_draw_func(move |area, cr, width, height| {
        let width = f64::from(width);
        let height = f64::from(height);
        let color = area.color();
        cr.set_source_rgba(
            f64::from(color.red()),
            f64::from(color.green()),
            f64::from(color.blue()),
            f64::from(color.alpha()) * 0.90,
        );
        cr.set_line_width(1.35);
        cr.set_line_cap(cairo::LineCap::Round);
        match kind {
            QuickControlIcon::Minus => {
                cr.move_to(width * 0.25, height * 0.5);
                cr.line_to(width * 0.75, height * 0.5);
            }
            QuickControlIcon::Plus => {
                cr.move_to(width * 0.25, height * 0.5);
                cr.line_to(width * 0.75, height * 0.5);
                cr.move_to(width * 0.5, height * 0.25);
                cr.line_to(width * 0.5, height * 0.75);
            }
            QuickControlIcon::Reset => {
                cr.arc(width * 0.52, height * 0.52, width * 0.30, -2.45, 2.15);
                cr.move_to(width * 0.18, height * 0.22);
                cr.line_to(width * 0.18, height * 0.48);
                cr.line_to(width * 0.42, height * 0.43);
            }
        }
        let _ = cr.stroke();
    });
    icon
}

pub(crate) fn scribe_icon() -> gtk::DrawingArea {
    let icon = gtk::DrawingArea::new();
    icon.add_css_class("okp-scribe-icon");
    icon.set_content_width(16);
    icon.set_content_height(16);
    icon.set_draw_func(|area, cr, width, height| {
        let width = f64::from(width);
        let height = f64::from(height);
        // Stroke colour comes from the stylesheet's palette role.
        let color = area.color();
        cr.set_source_rgba(
            color.red().into(),
            color.green().into(),
            color.blue().into(),
            color.alpha().into(),
        );
        cr.set_line_width(1.35);
        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_join(cairo::LineJoin::Round);
        cairo_rounded_rect(cr, 1.5, 3.0, width - 4.0, height - 6.0, 2.0);
        let _ = cr.stroke();
        cr.move_to(4.0, height - 3.0);
        cr.line_to(4.0, height - 0.8);
        cr.line_to(7.0, height - 3.0);
        let _ = cr.stroke();
        cr.move_to(width - 2.4, 0.8);
        cr.line_to(width - 2.4, 5.2);
        cr.move_to(width - 4.6, 3.0);
        cr.line_to(width - 0.2, 3.0);
        let _ = cr.stroke();
    });
    icon
}

pub(crate) fn read_subtitle_adjustments(state: &Rc<RefCell<PlayerState>>) -> (f64, f64) {
    let values = {
        let state = state.borrow();
        state
            .mpv
            .as_ref()
            .map(|mpv| (mpv.observed_subtitle_delay(), mpv.observed_subtitle_scale()))
    };

    values.unwrap_or((0.0, 1.0))
}

/// A step goes on from the delay that the subtitle has when the button is pressed: another one can be
/// on since the button was made.
pub(crate) fn apply_subtitle_adjustment(
    state: &Rc<RefCell<PlayerState>>,
    adjustment: SubtitleAdjustment,
) {
    let current = crate::file_choices::subtitle_delay(&state.borrow());
    let target = subtitle_delay_target(current, adjustment);
    if with_mpv(state, |mpv| mpv.set_subtitle_delay(target)) {
        save_current_preferences_with_subtitle_delay(state, target);
    }
}

/// `label` shows the delay from now on, whatever changes it.
pub(crate) fn show_subtitle_delay_in(state: &Rc<RefCell<PlayerState>>, label: &gtk::Label) {
    let mut state = state.borrow_mut();
    state.delay_labels.push(label.downgrade());
    refresh_delay_labels(&mut state);
}

pub(crate) fn refresh_delay_labels(state: &mut PlayerState) {
    if state.delay_labels.is_empty() {
        return;
    }
    let text = subtitle_delay::format_label(crate::file_choices::subtitle_delay(state));
    state.delay_labels.retain(|label| {
        let label = label.upgrade();
        if let Some(label) = &label {
            label.set_text(&text);
        }
        label.is_some()
    });
}

pub(crate) fn subtitle_delay_target(current_delay: f64, adjustment: SubtitleAdjustment) -> f64 {
    let target = match adjustment {
        SubtitleAdjustment::Delay(delta) => current_delay + delta,
        SubtitleAdjustment::SetDelay(value) => value,
    };
    let most = subtitle_delay::MAX_ENTRY_SECONDS;
    target.clamp(-most, most)
}

pub(crate) fn format_scale(scale: f64) -> String {
    format!("{:.0}%", scale * 100.0)
}

pub(crate) fn read_audio_delay(state: &Rc<RefCell<PlayerState>>) -> f64 {
    state
        .borrow()
        .mpv
        .as_ref()
        .map(Mpv::observed_audio_delay)
        .unwrap_or(0.0)
}

/// The OSD line echoed on an audio-delay change. Reuses the subtitle-delay
/// readout format (`Audio delay: +250 ms`) so both sync nudges read the same,
/// with an "Audio delay:" prefix that makes the surface unmistakable.
pub(crate) fn audio_delay_toast(seconds: f64) -> String {
    format!("Audio delay: {}", subtitle_delay::format_label(seconds))
}

/// Set the audio delay to an absolute value through the shared runtime path: the
/// mpv command, then the persisted per-file preference, then the OSD echo. Only
/// the audio delay is touched, never the subtitle delay. Returns the clamped
/// value that was applied so the caller can reflect it immediately — the pump
/// snapshot refreshes asynchronously, so the row cannot read the new value back
/// right away.
pub(crate) fn apply_audio_delay(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
    target_seconds: f64,
) -> Option<f64> {
    let target = okp_session::audio_settings::normalized_delay(target_seconds)?;
    if with_mpv(state, |mpv| mpv.set_audio_delay(target)) {
        // Persist the value we just applied. `observed_audio_delay()` reads the
        // async pump snapshot, which may still hold the previous delay, so a
        // reset to `0` could otherwise re-save the old delay.
        save_current_preferences_with_audio_delay(state, target);
        status_toast.show(&audio_delay_toast(target));
        Some(target)
    } else {
        None
    }
}

pub(crate) fn audio_delay_adjustment_row(
    delay_seconds: f64,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 6);
    row.add_css_class("okp-sub-adjust-row");

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let label = gtk::Label::new(Some("Delay"));
    label.add_css_class("okp-sub-adjust-label");
    label.set_xalign(0.0);
    label.set_width_chars(6);
    top.append(&label);

    let entry = gtk::Entry::new();
    entry.add_css_class("okp-sub-adjust-entry");
    gtk::prelude::EntryExt::set_alignment(&entry, 1.0);
    entry.set_input_purpose(gtk::InputPurpose::Number);
    entry.set_text(&subtitle_delay::format_entry(delay_seconds));
    entry.set_width_chars(8);
    entry.set_placeholder_text(Some("0"));
    top.append(&entry);

    let unit = gtk::Label::new(Some("ms"));
    unit.add_css_class("okp-sub-adjust-unit");
    top.append(&unit);

    let apply_button = gtk::Button::with_label("Apply");
    apply_button.add_css_class("okp-sub-adjust-button");
    top.append(&apply_button);

    let reset_button = gtk::Button::with_label("Reset");
    reset_button.add_css_class("okp-sub-adjust-button");
    top.append(&reset_button);

    row.append(&top);

    // The entry is the row's source of truth for the current delay: each nudge
    // reads it, applies the sum, and writes the clamped result straight back.
    // This keeps rapid taps accumulating correctly and the readout live without
    // waiting on the pump snapshot to catch up after the set.
    let quick = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    quick.set_halign(gtk::Align::End);
    for (text, delta) in [("-50", -0.05), ("+50", 0.05)] {
        let button = gtk::Button::with_label(text);
        button.add_css_class("okp-sub-adjust-button");
        let button_state = Rc::clone(state);
        let button_toast = Rc::clone(status_toast);
        let button_entry = entry.clone();
        button.connect_clicked(move |_| {
            // Reject unparsable text rather than treating it as zero, so a nudge
            // never silently replaces invalid input with a real delay.
            let Some(current) = entry_delay_seconds(&button_entry) else {
                mark_delay_entry_error(&button_entry);
                return;
            };
            if let Some(applied) = apply_audio_delay(&button_state, &button_toast, current + delta)
            {
                button_entry.set_text(&subtitle_delay::format_entry(applied));
            }
        });
        quick.append(&button);
    }
    row.append(&quick);

    let apply_state = Rc::clone(state);
    let apply_toast = Rc::clone(status_toast);
    let apply_entry = entry.clone();
    apply_button.connect_clicked(move |_| {
        apply_audio_delay_entry(&apply_entry, Rc::clone(&apply_state), &apply_toast);
    });

    let activate_state = Rc::clone(state);
    let activate_toast = Rc::clone(status_toast);
    entry.connect_activate(move |entry| {
        apply_audio_delay_entry(entry, Rc::clone(&activate_state), &activate_toast);
    });

    let reset_state = Rc::clone(state);
    let reset_toast = Rc::clone(status_toast);
    let reset_entry = entry.clone();
    reset_button.connect_clicked(move |_| {
        if let Some(applied) = apply_audio_delay(&reset_state, &reset_toast, 0.0) {
            reset_entry.set_text(&subtitle_delay::format_entry(applied));
        }
    });

    entry.connect_changed(|entry| {
        entry.remove_css_class("is-error");
    });

    row
}

/// The delay the entry currently spells out, in seconds, or `None` when the
/// text is not a valid delay. Callers reject invalid input the same way Apply
/// does instead of substituting a value.
pub(crate) fn entry_delay_seconds(entry: &gtk::Entry) -> Option<f64> {
    subtitle_delay::parse_entry_seconds(entry.text().as_str())
}

/// Flag a delay entry as rejected: mark it errored and pull focus back so the
/// user can correct the text.
pub(crate) fn mark_delay_entry_error(entry: &gtk::Entry) {
    entry.add_css_class("is-error");
    entry.grab_focus();
}

pub(crate) fn apply_audio_delay_entry(
    entry: &gtk::Entry,
    state: Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) {
    let Some(delay_seconds) = entry_delay_seconds(entry) else {
        mark_delay_entry_error(entry);
        return;
    };

    if let Some(applied) = apply_audio_delay(&state, status_toast, delay_seconds) {
        // Normalize the field to the stored/clamped whole-millisecond value.
        entry.set_text(&subtitle_delay::format_entry(applied));
    }
}

#[cfg(test)]
type TrackReadHook = Option<Box<dyn FnOnce()>>;

#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_TRACKS_READ: RefCell<TrackReadHook> = const { RefCell::new(None) };
}

pub(crate) fn read_tracks(state: &Rc<RefCell<PlayerState>>) -> Vec<Track> {
    let tracks = state
        .borrow()
        .mpv
        .as_ref()
        .map(Mpv::observed_tracks)
        .unwrap_or_default();
    #[cfg(test)]
    AFTER_TRACKS_READ.with(|hook| {
        let callback = hook.take();
        if let Some(callback) = callback {
            callback();
        }
    });
    tracks
}

pub(crate) fn read_tracks_and_secondary_subtitle(
    state: &Rc<RefCell<PlayerState>>,
) -> (Vec<Track>, Option<i64>) {
    state
        .borrow()
        .mpv
        .as_ref()
        .map(Mpv::observed_tracks_and_secondary_subtitle)
        .unwrap_or_default()
}

pub(crate) use okp_core::subtitle_search::SubtitleSearchSource;

pub(crate) fn selected_subtitle_search_source(
    tracks: &[Track],
    secondary_subtitle_id: Option<i64>,
    current_file: Option<&Path>,
) -> SubtitleSearchSource {
    okp_core::subtitle_search::select_subtitle_search_source(
        tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Subtitle)
            .map(|track| okp_core::subtitle_search::SubtitleSearchTrack {
                id: track.id,
                selected: track.selected,
                external: track.external,
                external_filename: track.external_filename.as_deref(),
            }),
        secondary_subtitle_id,
        current_file,
    )
}

pub(crate) fn open_subtitle_search_dialog(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    let (current_file, source_generation) = {
        let state = state.borrow();
        (state.current_file.clone(), state.source_generation)
    };
    let (tracks, secondary_id) = read_tracks_and_secondary_subtitle(&state);
    let source = selected_subtitle_search_source(&tracks, secondary_id, current_file.as_deref());
    let SubtitleSearchSource::Available(path) = source else {
        status_toast.show(source.message());
        return;
    };

    status_toast.show("Loading subtitle search");
    let expected_path = path.clone();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let result = load_subtitle_search_index(path);
        let _ = sender.send(result);
    });

    let parent = parent.clone();
    glib::timeout_add_local(Duration::from_millis(40), move || {
        match receiver.try_recv() {
            Ok(Ok(index)) => {
                let current_file = {
                    let current = state.borrow();
                    if current.source_generation != source_generation {
                        status_toast.show("Subtitle track changed while loading");
                        return glib::ControlFlow::Break;
                    }
                    current.current_file.clone()
                };
                let (tracks, secondary_id) = read_tracks_and_secondary_subtitle(&state);
                let current_source =
                    selected_subtitle_search_source(&tracks, secondary_id, current_file.as_deref());
                if current_source != SubtitleSearchSource::Available(expected_path.clone()) {
                    status_toast.show("Subtitle track changed while loading");
                    return glib::ControlFlow::Break;
                }

                show_subtitle_search_dialog(
                    &parent,
                    Rc::clone(&state),
                    Rc::clone(&status_toast),
                    index,
                );
                glib::ControlFlow::Break
            }
            Ok(Err(SubtitleSearchLoadError::ReadFailed { path, error })) => {
                eprintln!("Failed to read subtitle file '{}': {error}", path.display());
                status_toast.show("Could not read subtitle file");
                glib::ControlFlow::Break
            }
            Ok(Err(SubtitleSearchLoadError::UnsupportedFormat)) => {
                status_toast.show("Search supports SRT, ASS and LRC subtitle files");
                glib::ControlFlow::Break
            }
            Ok(Err(SubtitleSearchLoadError::TooLarge)) => {
                status_toast.show("Subtitle file is too large to search");
                glib::ControlFlow::Break
            }
            Ok(Err(SubtitleSearchLoadError::Empty)) => {
                status_toast.show("No searchable subtitle cues");
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => {
                status_toast.show("Could not read subtitle file");
                glib::ControlFlow::Break
            }
        }
    });
}

#[derive(Debug)]
pub(crate) enum SubtitleSearchLoadError {
    ReadFailed {
        path: PathBuf,
        error: std::io::Error,
    },
    UnsupportedFormat,
    TooLarge,
    Empty,
}

pub(crate) fn load_subtitle_search_index(
    path: PathBuf,
) -> Result<subtitle_search::SubtitleCueIndex, SubtitleSearchLoadError> {
    let failed = |error| SubtitleSearchLoadError::ReadFailed {
        path: path.clone(),
        error,
    };
    let limit = subtitle_search::MAX_SEARCHABLE_SUBTITLE_BYTES;
    if fs::metadata(&path).map_err(failed)?.len() > limit {
        return Err(SubtitleSearchLoadError::TooLarge);
    }
    // As the engine reads it: not every file is UTF-8.
    let text = okp_core::subtitle_text::decode(&fs::read(&path).map_err(failed)?);
    let Some(index) = subtitle_search::SubtitleCueIndex::from_path_text(&path, Some(&text)) else {
        return Err(SubtitleSearchLoadError::UnsupportedFormat);
    };

    if index.is_empty() {
        return Err(SubtitleSearchLoadError::Empty);
    }

    Ok(index)
}

#[allow(deprecated)]
pub(crate) fn show_subtitle_search_dialog(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    index: subtitle_search::SubtitleCueIndex,
) {
    let dialog = gtk::Dialog::builder()
        .title("Search Subtitles")
        .transient_for(parent)
        .modal(true)
        .default_width(460)
        .build();
    window_frame::command(&dialog);
    dialog.add_button("Close", gtk::ResponseType::Close);

    let content = dialog.content_area();
    content.set_spacing(10);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);

    content.append(&command_dialog_title("Search Subtitles"));

    let entry_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let entry = gtk::Entry::new();
    entry.set_hexpand(true);
    entry.set_placeholder_text(Some("Cue text"));
    entry_row.append(&entry);

    let search_button = gtk::Button::with_label("Search");
    search_button.add_css_class("okp-sub-adjust-button");
    entry_row.append(&search_button);
    content.append(&entry_row);

    let status = gtk::Label::new(Some("Enter subtitle text"));
    status.add_css_class("okp-info-label");
    status.set_xalign(0.0);
    status.set_wrap(true);
    content.append(&status);

    let results = gtk::Box::new(gtk::Orientation::Vertical, 4);
    content.append(&results);

    let index = Rc::new(index);
    let render_results = Rc::new({
        let results = results.clone();
        let status = status.clone();
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        move |query: &str| {
            clear_box(&results);
            let matches = index.search(query, 8);
            if query.trim().is_empty() {
                status.set_text("Enter subtitle text");
                return;
            }
            if matches.is_empty() {
                status.set_text("No matching cues");
                return;
            }

            status.set_text(&format!(
                "{} matching cue{}",
                matches.len(),
                plural_s(matches.len())
            ));
            for cue in matches {
                let label = format!("{}  {}", time_code::format(cue.start_seconds), cue.text);
                let button = track_button(&label, false);
                let seek_state = Rc::clone(&state);
                let seek_toast = Rc::clone(&status_toast);
                button.connect_clicked(move |_| {
                    let subtitle_delay = read_subtitle_adjustments(&seek_state).0;
                    let Some(target) =
                        subtitle_search::delayed_cue_seek_target(cue.start_seconds, subtitle_delay)
                    else {
                        seek_toast.show("Could not seek");
                        return;
                    };
                    if seek_to_time(&seek_state, target) {
                        seek_toast.show(&format!("Jumped to {}", time_code::format(target)));
                    } else {
                        seek_toast.show("Could not seek");
                    }
                });
                results.append(&button);
            }
        }
    });

    let button_entry = entry.clone();
    let button_render = Rc::clone(&render_results);
    search_button.connect_clicked(move |_| {
        button_render(button_entry.text().as_str());
    });

    let activate_render = Rc::clone(&render_results);
    entry.connect_activate(move |entry| {
        activate_render(entry.text().as_str());
    });

    dialog.connect_response(|dialog, _| dialog.close());
    dialog.present();
    entry.grab_focus();
}

pub(crate) fn open_subtitle_search_preview(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    let index = subtitle_search::SubtitleCueIndex::from_srt_text(Some(
        "1\n00:00:04,500 --> 00:00:06,000\nThe first matching subtitle line\n\n\
         2\n00:00:12,250 --> 00:00:14,000\nAnother matching cue",
    ));
    show_subtitle_search_dialog(parent, state, status_toast, index);
}

pub(crate) fn schedule_audio_device_restore(state: &Rc<RefCell<PlayerState>>) {
    let device = state.borrow().settings.audio_device().trim().to_owned();
    state.borrow_mut().pending_audio_device_restore =
        should_restore_audio_device(&device).then(|| PendingAudioDeviceRestore::new(device));
}

pub(crate) fn try_pending_audio_device_restore(state: &Rc<RefCell<PlayerState>>) {
    let Some(pending) = state.borrow().pending_audio_device_restore.clone() else {
        return;
    };

    let restore_result = {
        let state = state.borrow();
        let Some(mpv) = state.mpv.as_ref() else {
            return;
        };
        mpv.restore_audio_device(&pending.name)
    };

    match restore_result {
        Ok(true) => state.borrow_mut().pending_audio_device_restore = None,
        Ok(false) => record_audio_device_restore_miss(state, pending, None),
        Err(error) => record_audio_device_restore_miss(state, pending, Some(error.to_string())),
    }
}

pub(crate) fn record_audio_device_restore_miss(
    state: &Rc<RefCell<PlayerState>>,
    pending: PendingAudioDeviceRestore,
    error: Option<String>,
) {
    let next = next_audio_device_restore_retry(pending.clone(), AUDIO_DEVICE_RESTORE_MAX_ATTEMPTS);
    if next.is_none() {
        if let Some(error) = error {
            eprintln!(
                "Failed to restore saved audio output '{}': {error}",
                pending.name
            );
        } else {
            eprintln!(
                "Saved audio output '{}' is not available after {AUDIO_DEVICE_RESTORE_MAX_ATTEMPTS} attempts",
                pending.name
            );
        }
    }
    state.borrow_mut().pending_audio_device_restore = next;
}

pub(crate) fn should_restore_audio_device(device: &str) -> bool {
    let device = device.trim();
    !device.is_empty() && device != AUDIO_DEVICE_AUTO
}

pub(crate) fn next_audio_device_restore_retry(
    mut pending: PendingAudioDeviceRestore,
    max_attempts: u8,
) -> Option<PendingAudioDeviceRestore> {
    pending.attempts = pending.attempts.saturating_add(1);
    (pending.attempts < max_attempts).then_some(pending)
}

#[cfg(test)]
pub(crate) fn read_secondary_subtitle_id(state: &Rc<RefCell<PlayerState>>) -> Option<i64> {
    let state = state.borrow();
    state
        .mpv
        .as_ref()
        .and_then(Mpv::observed_secondary_subtitle_id)
}

pub(crate) fn primary_subtitle_preset_applicability(
    tracks: &[Track],
    secondary_subtitle_id: Option<i64>,
) -> okp_core::subtitle_tracks::SubtitlePresetApplicability {
    okp_core::subtitle_tracks::primary_preset_applicability(
        tracks
            .iter()
            .map(|track| okp_core::subtitle_tracks::SubtitleTrackMetadata {
                id: track.id,
                selected: track.selected,
                codec: track.codec.as_deref(),
                external_filename: track.external_filename.as_deref(),
            }),
        secondary_subtitle_id,
    )
}

pub(crate) fn track_button(text: &str, selected: bool) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-track-row");
    if selected {
        button.add_css_class("is-selected");
    }

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);

    // A reserved leading column carries the accent check for the selected row.
    // Toggling opacity (rather than visibility) keeps every label aligned on the
    // same left edge whether or not its row is selected, so the "Off"/track list
    // reads as one column instead of jumping when the selection moves.
    let check = selection_check_icon();
    check.set_opacity(if selected { 1.0 } else { 0.0 });
    row.append(&check);

    let label = gtk::Label::new(Some(text));
    label.add_css_class("okp-track-row-label");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(pango::EllipsizeMode::End);
    row.append(&label);

    button.set_child(Some(&row));
    button
}

pub(crate) fn audio_track_button(name: &str, detail: &str, selected: bool) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-track-row");
    button.add_css_class("okp-audio-track-row");
    if selected {
        button.add_css_class("is-selected");
    }

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let check = selection_check_icon();
    check.set_opacity(if selected { 1.0 } else { 0.0 });
    row.append(&check);

    let labels = gtk::Box::new(gtk::Orientation::Vertical, 0);
    labels.set_hexpand(true);

    let name_label = gtk::Label::new(Some(name));
    name_label.add_css_class("okp-audio-track-name");
    name_label.set_xalign(0.0);
    name_label.set_ellipsize(pango::EllipsizeMode::End);
    labels.append(&name_label);

    if !detail.is_empty() {
        let detail_label = gtk::Label::new(Some(detail));
        detail_label.add_css_class("okp-audio-track-detail");
        detail_label.set_xalign(0.0);
        detail_label.set_ellipsize(pango::EllipsizeMode::End);
        labels.append(&detail_label);
    }

    row.append(&labels);
    button.set_child(Some(&row));
    button
}

pub(crate) fn selection_check_icon() -> gtk::DrawingArea {
    let icon = gtk::DrawingArea::new();
    icon.add_css_class("okp-track-check");
    icon.set_content_width(14);
    icon.set_content_height(14);
    icon.set_valign(gtk::Align::Center);
    icon.set_draw_func(|area, cr, width, height| {
        let width = f64::from(width);
        let height = f64::from(height);
        // Stroke colour comes from the stylesheet's palette role.
        let color = area.color();
        cr.set_source_rgba(
            color.red().into(),
            color.green().into(),
            color.blue().into(),
            color.alpha().into(),
        );
        cr.set_line_width(1.8);
        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_join(cairo::LineJoin::Round);
        cr.move_to(width * 0.18, height * 0.52);
        cr.line_to(width * 0.42, height * 0.74);
        cr.line_to(width * 0.82, height * 0.28);
        let _ = cr.stroke();
    });
    icon
}

pub(crate) fn empty_track_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("okp-track-empty");
    label.set_xalign(0.0);
    label.set_wrap(true);
    label
}

pub(crate) fn divider() -> gtk::Separator {
    let divider = gtk::Separator::new(gtk::Orientation::Horizontal);
    divider.add_css_class("okp-track-divider");
    divider
}

pub(crate) fn preview_tracks(kind: TrackKind) -> Option<Vec<Track>> {
    let state = env::var("OKP_PLAYER_POPOVER_PREVIEW_STATE").ok()?;
    let tracks = match (state.as_str(), kind) {
        ("subtitle-selected", TrackKind::Subtitle) => vec![
            Track {
                id: 1,
                kind,
                selected: true,
                external: false,
                external_filename: None,
                default: true,
                forced: false,
                hearing_impaired: false,
                visual_impaired: false,
                title: Some("English".to_owned()),
                lang: Some("eng".to_owned()),
                codec: Some("ass".to_owned()),
                audio_channels: None,
            },
            Track {
                id: 2,
                kind,
                selected: false,
                external: true,
                external_filename: Some("Episode 1.en.srt".to_owned()),
                default: false,
                forced: false,
                hearing_impaired: false,
                visual_impaired: false,
                title: Some("English SDH".to_owned()),
                lang: Some("eng".to_owned()),
                codec: Some("subrip".to_owned()),
                audio_channels: None,
            },
            Track {
                id: 3,
                kind,
                selected: false,
                external: false,
                external_filename: None,
                default: false,
                forced: false,
                hearing_impaired: false,
                visual_impaired: false,
                title: Some("English Forced".to_owned()),
                lang: Some("eng".to_owned()),
                codec: Some("hdmv_pgs_subtitle".to_owned()),
                audio_channels: None,
            },
        ],
        ("subtitle-empty", TrackKind::Subtitle) => Vec::new(),
        ("subtitle-srt-selected", TrackKind::Subtitle) => vec![Track {
            id: 2,
            kind,
            selected: true,
            external: true,
            external_filename: Some("Episode 1.en.srt".to_owned()),
            default: false,
            forced: false,
            hearing_impaired: false,
            visual_impaired: false,
            title: Some("English SDH".to_owned()),
            lang: Some("eng".to_owned()),
            codec: Some("subrip".to_owned()),
            audio_channels: None,
        }],
        ("subtitle-searchable", TrackKind::Subtitle) => vec![Track {
            id: 2,
            kind,
            selected: true,
            external: true,
            external_filename: Some("subtest.srt".to_owned()),
            default: false,
            forced: false,
            hearing_impaired: false,
            visual_impaired: false,
            title: Some("English SDH".to_owned()),
            lang: Some("eng".to_owned()),
            codec: Some("subrip".to_owned()),
            audio_channels: None,
        }],
        ("audio-selected", TrackKind::Audio) => vec![
            Track {
                id: 1,
                kind,
                selected: true,
                external: false,
                external_filename: None,
                default: true,
                forced: false,
                hearing_impaired: false,
                visual_impaired: false,
                title: Some("English".to_owned()),
                lang: Some("eng".to_owned()),
                codec: Some("eac3".to_owned()),
                audio_channels: Some("5.1".to_owned()),
            },
            Track {
                id: 2,
                kind,
                selected: false,
                external: false,
                external_filename: None,
                default: false,
                forced: false,
                hearing_impaired: false,
                visual_impaired: false,
                title: Some("Director's Commentary".to_owned()),
                lang: Some("eng".to_owned()),
                codec: Some("aac".to_owned()),
                audio_channels: Some("2.0".to_owned()),
            },
        ],
        ("audio-empty", TrackKind::Audio) => Vec::new(),
        _ => return None,
    };
    Some(tracks)
}

/// The one-line descriptor for a track row. Selection is shown by the row's
/// leading check (see [`track_button`]), so the text carries only the track's
/// name and its format tags — no "On" prefix that would shift long titles. The
/// composition itself is portable domain logic and lives in
/// [`okp_core::track_label`] (freeze-boundary); the shell only wires the string.
pub(crate) fn track_label(track: &Track) -> String {
    if track.kind == TrackKind::Audio {
        return okp_core::track_label::audio_track_label(
            track.id,
            track.title.as_deref(),
            track.lang.as_deref(),
            track.audio_channels.as_deref(),
            track.codec.as_deref(),
        );
    }

    okp_core::track_label::subtitle_track_label(
        track.id,
        track.title.as_deref(),
        track.lang.as_deref(),
        track.codec.as_deref(),
        track.external_filename.as_deref(),
        track.external,
        track.default,
    )
}

/// What the page of a film of a server says for the subtitles inside it, by their numbers. Empty for
/// every other film. `tracks` has all subtitles of the film.
pub(crate) fn served_labels(
    state: &Rc<RefCell<PlayerState>>,
    tracks: &[Track],
) -> HashMap<i64, String> {
    let inside: Vec<_> = tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Subtitle && !track.external)
        .map(|track| (track.id, track.lang.as_deref()))
        .collect();
    let state = state.borrow();
    let location = state.current_url.as_deref();
    location
        .map(|location| okp_core::jellyfin::inside_subtitle_labels(location, &inside))
        .unwrap_or_default()
}

/// The descriptors of the rows of one list. Two that read the same are told apart by the number of
/// their track, as two transcripts of one video are.
pub(crate) fn track_labels(tracks: &[Track], served: &HashMap<i64, String>) -> Vec<String> {
    let label = |track: &Track| {
        let served = served
            .get(&track.id)
            .filter(|_| track.kind == TrackKind::Subtitle && !track.external);
        served.cloned().unwrap_or_else(|| track_label(track))
    };
    let labels: Vec<_> = tracks.iter().map(label).collect();
    let rows: Vec<_> = tracks
        .iter()
        .map(|track| track.id)
        .zip(labels.iter().map(String::as_str))
        .collect();
    let suffixes = okp_core::track_label::duplicate_label_suffixes(&rows);
    let told_apart = labels
        .iter()
        .zip(suffixes)
        .map(|(label, suffix)| match suffix {
            Some(suffix) => format!("{label} · {suffix}"),
            None => label.clone(),
        });
    told_apart.collect()
}

pub(crate) fn track_base_label(track: &Track) -> String {
    okp_core::track_label::primary_track_name(
        track.id,
        track.title.as_deref(),
        track.lang.as_deref(),
    )
}

pub(crate) fn drain_mpv_events(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &StatusToast,
) -> Option<VideoDimensions> {
    let events = {
        let mut state = state.borrow_mut();
        let player = &mut *state;
        let mpv = player.mpv.as_ref()?;
        player
            .resolved_playback
            .take_entry_events(mpv, &mut player.url_resolver)
    };

    let mut auto_fit_dimensions = None;
    for okp_mpv::EntryEvent {
        event,
        playlist_entry_id,
    } in events
    {
        if crate::mpv_bridge::event_needs_embed_parent_commit(&event) {
            crate::mpv_bridge::commit_native_embed_parent(&state.borrow());
        }
        // During extraction, these belong to the old engine source that was stopped.
        // Likewise, any lifecycle event stamped with an older libmpv playlist entry id
        // belongs to a superseded source (#769).
        if !matches!(
            event,
            MpvEvent::CommandReply { .. } | MpvEvent::ScreenshotRawReply { .. }
        ) && (state.borrow().url_resolver.is_resolving()
            || is_stale_engine_entry(state, playlist_entry_id))
        {
            continue;
        }
        match event {
            MpvEvent::DecoderWarning {
                path,
                diagnostic_messages,
            } => {
                // Diagnostic only. The engine logged a decoder problem, not a
                // failed source, so tell the user what it said and let playback
                // continue; `EndFile` is what fails a source.
                if let Some(diagnostic) = runtime_decoder_notice(
                    state,
                    playlist_entry_id,
                    path.as_deref(),
                    &diagnostic_messages,
                ) {
                    status_toast.show_notice(&diagnostic.message);
                }
            }
            MpvEvent::FileLoaded { video_dimensions } => {
                okp_core::open_trace::mark("mpv file-loaded");
                crate::load_steps::log_load_step("file-loaded");
                auto_fit_dimensions = auto_fit_dimensions.or(video_dimensions);
                // The source is loaded; its first frame can arrive later at PlaybackRestart.
                // `Failed` here can only come from a failure libmpv confirmed
                // (an `EndFile` error, or EOF carrying a codec diagnostic):
                // opening anything new resets the surface to `Loading` first,
                // and a decoder log message no longer fails a source at all. So
                // leave a confirmed failure standing rather than letting a late
                // `FileLoaded` erase its diagnostic.
                let loaded = {
                    let mut state = state.borrow_mut();
                    if state.media_load_state != network_media::MediaLoadState::Failed {
                        state.media_load_state = network_media::MediaLoadState::Playing;
                        state.last_load_diagnostic = None;
                        true
                    } else {
                        false
                    }
                };
                if loaded {
                    crate::load_steps::log_load_step("playing");
                    // The session history follows the loaded media and hands back the
                    // choices remembered for it.
                    history_media_loaded(state);
                }
                try_pending_audio_device_restore(state);
                try_pending_playback_preferences(state);
                // Companion launch hints win over remembered track preferences for this open only.
                try_pending_launch_tracks(state);
                if env::var_os("OKP_DEBUG_IDLE_RETURN_SMOKE").is_some() {
                    eprintln!("idle-return-smoke: file-loaded");
                }
                if env::var_os("OKP_DEBUG_PLAYLIST_SMOKE").is_some() {
                    let state = state.borrow();
                    let list = state.playlist.list();
                    eprintln!(
                        "playlist-smoke: file-loaded {} index={} count={}",
                        state
                            .current_file
                            .as_deref()
                            .and_then(Path::file_name)
                            .map(|name| name.to_string_lossy())
                            .unwrap_or_default(),
                        list.current_index()
                            .map_or_else(|| "none".to_owned(), |index| index.to_string()),
                        list.len()
                    );
                }
            }
            MpvEvent::ExternalFileFailed {
                path,
                diagnostic_messages,
            } => {
                // A refused separate audio URL leaves the video playing silent:
                // resolve the page again instead (#1273).
                retry_refused_stream(state, path.as_deref(), &diagnostic_messages);
            }
            MpvEvent::PlaybackRestart { path } => {
                okp_core::open_trace::mark("mpv playback-restart");
                record_ready_url_poster(state, path.as_deref());
            }
            MpvEvent::VideoReconfig { video_dimensions } => {
                okp_core::open_trace::mark("mpv video-reconfig");
                auto_fit_dimensions = auto_fit_dimensions.or(video_dimensions);
                // libmpv also reports a reconfig after it tears the video output down
                // (close media, end of a video), and its render update callback stays
                // silent then: repaint once so the area clears instead of keeping the
                // last frame (#1277).
                crate::mpv_bridge::request_video_redraw(&state.borrow());
            }
            MpvEvent::EndFile {
                reason,
                path,
                diagnostic_messages,
                last_duration,
            } if reason.is_eof() => {
                let failed = apply_endfile_eof_diagnostic(
                    state,
                    playlist_entry_id,
                    path.as_deref(),
                    &diagnostic_messages,
                );
                if failed && fallback_cached_replay_to_url(state, path.as_deref()) {
                    status_toast.show("Cached replay was unavailable — streaming instead");
                } else if !failed
                    && crate::playlist_ops::film_broke_off(
                        state,
                        playlist_entry_id,
                        path.as_deref(),
                    )
                {
                    // Its card is in front.
                } else if !failed && !handle_interrupted_eof(state, path.as_deref(), last_duration)
                {
                    let advanced = current_item_ended(
                        state,
                        playlist_entry_id,
                        path.as_deref(),
                        last_duration,
                    );
                    if env::var_os("OKP_DEBUG_IDLE_RETURN_SMOKE").is_some()
                        && !advanced
                        && !has_loaded_media(state)
                    {
                        eprintln!("idle-return-smoke: eof-idle");
                    }
                }
            }
            MpvEvent::EndFile {
                reason: EndFileReason::Error(error),
                path,
                diagnostic_messages,
                last_duration: _,
            } => {
                // The engine rejected the source (e.g. a 404 stream). Transition the
                // transport surface to `Failed` and store the short reason for the Copy
                // details action on the in-canvas card. A local-file error is surfaced
                // too, with URL Retry disabled. The
                // staleness guard (drop an error whose source was superseded) lives in
                // `apply_endfile_error` so it is unit-testable without an engine.
                if fallback_cached_replay_to_url(state, path.as_deref()) {
                    status_toast.show("Cached replay was unavailable — streaming instead");
                } else if !fallback_guest_or_kept_stream(state, path.as_deref())
                    && !retry_refused_stream(state, path.as_deref(), &diagnostic_messages)
                {
                    apply_endfile_error(
                        state,
                        error,
                        playlist_entry_id,
                        path.as_deref(),
                        &diagnostic_messages,
                    );
                }
            }
            MpvEvent::AudioGraphFailed { message } => {
                state.borrow_mut().karaoke.record_graph_failure(message);
            }
            MpvEvent::CommandReply { request_id, error } => {
                let subtitle = complete_subtitle_import(&mut state.borrow_mut(), request_id, error);
                match subtitle {
                    Some(false) => status_toast.show("Could not add subtitles"),
                    Some(true) => {}
                    None => complete_screenshot_capture(state, status_toast, request_id, error),
                }
            }
            MpvEvent::ScreenshotRawReply { request_id, frame } => {
                complete_raw_screenshot(state, status_toast, request_id, frame);
            }
            _ => {}
        }
    }

    auto_fit_dimensions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{
        AppStylesheet, descendants_with_class, find_descendant, on_gtk_thread, settle_main_loop,
        test_application,
    };

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn more_menu_media_info_presents_the_companion_window() {
        on_gtk_thread(|| {
            let app = test_application();
            let parent = gtk::ApplicationWindow::builder().application(&app).build();
            let anchor = gtk::MenuButton::new();
            let popover = gtk::Popover::new();
            anchor.set_popover(Some(&popover));
            parent.set_child(Some(&anchor));
            parent.present();

            let root = tempfile::tempdir().unwrap();
            let state = Rc::new(RefCell::new(PlayerState {
                settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
                current_file: Some(root.path().join("film.mkv")),
                ..PlayerState::default()
            }));
            let toast = Rc::new(StatusToast::new());
            let window = build_companion_window(
                &parent,
                &state,
                CompanionWindowKind::MediaInfo,
                "Media Information",
            );
            assert!(!window.is_mapped());

            let reach = PlayerCommandReach {
                play: gtk::Button::new(),
                screenshot: gtk::Button::new(),
                fullscreen: gtk::Button::new(),
                chapters: gtk::Button::new(),
                window_bounds: Rc::new(RefCell::new(None)),
            };
            populate_command_popover(
                &popover,
                &parent,
                state,
                toast,
                &reach,
                PlayerCommandSurface::More,
            );
            popover.popup();
            let press = |text: &str| {
                let row = descendants_with_class(popover.upcast_ref(), "okp-command-row")
                    .into_iter()
                    .find(|row| {
                        find_descendant::<gtk::Label>(row).is_some_and(|label| label.text() == text)
                    })
                    .unwrap_or_else(|| panic!("missing More menu row {text}"));
                let button = row.downcast_ref::<gtk::Button>().unwrap();
                assert!(button.is_sensitive(), "More menu row {text} is disabled");
                button.emit_clicked();
            };
            press("Tools / Advanced");
            press("Media info...");
            settle_main_loop(20);
            assert!(window.is_mapped(), "Media info should present its window");
            assert!(!popover.is_visible(), "Media info should close the menu");
            window.destroy();
            parent.destroy();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn the_command_menu_walks_its_pages_and_runs_the_first_match_of_a_search() {
        on_gtk_thread(|| {
            let window = gtk::ApplicationWindow::builder()
                .application(&test_application())
                .default_width(900)
                .default_height(700)
                .build();
            let anchor = gtk::MenuButton::new();
            let popover = gtk::Popover::new();
            anchor.set_popover(Some(&popover));
            window.set_child(Some(&anchor));
            window.present();
            settle_main_loop(20);

            let root = tempfile::tempdir().unwrap();
            let state = Rc::new(RefCell::new(PlayerState {
                settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
                current_file: Some(root.path().join("film.mkv")),
                ..PlayerState::default()
            }));
            let reach = PlayerCommandReach {
                play: gtk::Button::new(),
                screenshot: gtk::Button::new(),
                fullscreen: gtk::Button::new(),
                chapters: gtk::Button::new(),
                window_bounds: Rc::new(RefCell::new(None)),
            };
            let screenshots = Rc::new(Cell::new(0));
            let taken = Rc::clone(&screenshots);
            reach
                .screenshot
                .connect_clicked(move |_| taken.set(taken.get() + 1));

            let rows = || descendants_with_class(popover.upcast_ref(), "okp-command-row");
            let labels = || -> Vec<String> {
                descendants_with_class(popover.upcast_ref(), "okp-command-row-label")
                    .into_iter()
                    .filter_map(|label| label.downcast::<gtk::Label>().ok())
                    .map(|label| label.text().into())
                    .collect()
            };
            let press = |label: &str| {
                let index = labels()
                    .iter()
                    .position(|shown| shown == label)
                    .unwrap_or_else(|| panic!("no row {label}"));
                rows()[index]
                    .downcast_ref::<gtk::Button>()
                    .unwrap()
                    .emit_clicked();
            };
            let home = [
                "Play / Pause",
                "Subtitles",
                "Audio",
                "Chapters",
                "Screenshot",
                "Fullscreen",
                "Video",
                "Playback",
                "Window",
                "Tools / Advanced",
                "Close Media",
                "Settings...",
                "Send Feedback…",
            ];

            // The three dots and a right click show the same menu.
            for (opened, surface) in [
                PlayerCommandSurface::More,
                PlayerCommandSurface::ContextMenu,
            ]
            .into_iter()
            .enumerate()
            {
                popover.popup();
                populate_command_popover(
                    &popover,
                    &window,
                    Rc::clone(&state),
                    Rc::new(StatusToast::new()),
                    &reach,
                    surface,
                );
                settle_main_loop(5);
                assert_eq!(labels(), home, "{surface:?}");

                press("Playback");
                assert_eq!(labels()[0], "Playback", "the way back stands first");
                assert_eq!(
                    labels().len(),
                    PlayerCommandMenuPage::Playback.commands().len() + 1
                );
                press("Playback");
                assert_eq!(labels(), home, "back from the page");

                let search = find_descendant::<gtk::Entry>(popover.upcast_ref()).unwrap();
                assert_eq!(
                    search.icon_name(gtk::EntryIconPosition::Primary).as_deref(),
                    Some("okp-system-search-symbolic")
                );
                search.set_text("no such command");
                assert!(labels().is_empty());
                assert_eq!(
                    descendants_with_class(popover.upcast_ref(), "okp-command-no-results").len(),
                    1,
                    "a search without a match says so"
                );
                search.set_text("screenshot");
                assert_eq!(labels()[0], "Screenshot");
                search.emit_activate();
                assert_eq!(
                    screenshots.get(),
                    opened + 1,
                    "Enter takes the screenshot, once"
                );
                settle_main_loop(20);
                assert!(!popover.is_visible(), "and closes the menu");
            }
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_high_contrast_theme_reaches_the_search_of_the_command_menu() {
        on_gtk_thread(|| {
            let _css = AppStylesheet::install();
            let window = gtk::ApplicationWindow::builder()
                .application(&test_application())
                .build();
            let anchor = gtk::MenuButton::new();
            let popover = gtk::Popover::new();
            popover.add_css_class("okp-command-popover");
            anchor.set_popover(Some(&popover));
            window.set_child(Some(&anchor));
            let reach = PlayerCommandReach {
                play: gtk::Button::new(),
                screenshot: gtk::Button::new(),
                fullscreen: gtk::Button::new(),
                chapters: gtk::Button::new(),
                window_bounds: Rc::new(RefCell::new(None)),
            };
            let desktop = gtk::Settings::default().expect("the settings of the display");
            let theme = desktop.gtk_theme_name();
            desktop.set_gtk_theme_name(Some("HighContrast"));
            populate_command_popover(
                &popover,
                &window,
                Rc::new(RefCell::new(PlayerState::default())),
                Rc::new(StatusToast::new()),
                &reach,
                PlayerCommandSurface::More,
            );
            let search = find_descendant::<gtk::Entry>(popover.upcast_ref()).unwrap();
            let ink = search.color();
            let dark = popover.has_css_class("is-dark");
            desktop.set_gtk_theme_name(theme.as_deref());
            window.destroy();
            let full = if dark {
                gdk::RGBA::WHITE
            } else {
                gdk::RGBA::BLACK
            };
            assert_eq!(ink, full, "text without transparency");
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn online_subtitle_search_is_announced_but_cannot_be_pressed() {
        on_gtk_thread(|| {
            let window = gtk::ApplicationWindow::builder()
                .application(&test_application())
                .build();
            let popover = gtk::Popover::new();
            populate_subtitle_popover(
                &popover,
                &window,
                Rc::new(RefCell::new(PlayerState::default())),
                Rc::new(StatusToast::new()),
            );
            let rows = descendants_with_class(popover.upcast_ref(), "okp-online-subtitle-row");
            assert_eq!(rows.len(), 1);
            let label = descendants_with_class(&rows[0], "okp-track-row-label")[0]
                .clone()
                .downcast::<gtk::Label>()
                .unwrap();
            assert_eq!(label.text(), "Find subtitles online…");
            assert!(!rows[0].is_sensitive(), "there is no provider to ask");
            assert!(rows[0].tooltip_text().is_some(), "and the row says why");
            window.destroy();
        });
    }
}
