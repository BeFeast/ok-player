//! Home: the item to continue, what was played recently, and the first-run start page.
//!
//! The media is the subject. The lead names one thing to go back to - the video playing
//! right now, else the most recent item that can be resumed - and the rows under it list
//! the rest as compact tiles, so an item without artwork costs a small glyph, not a
//! poster-sized blank. Opening a file or a link is the job of the top strip and the sidebar;
//! Home repeats it only when there is nothing else to show.

use super::*;
use okp_core::history_format::HistoryStateKind;
use okp_core::recents_shelf::HistoryItem;

/// Recent items listed under the lead.
const HOME_RECENT_LIMIT: usize = 6;
pub(crate) const MEDIA_THUMB_WIDTH: i32 = 96;
pub(crate) const MEDIA_THUMB_HEIGHT: i32 = 54;

/// The 16:9 picture of a history item, or an honest small glyph where there is none: a
/// film strip, a note, or a warning for media that is gone.
pub(crate) fn media_thumb(
    item: &HistoryItem,
    available: bool,
    width: i32,
    height: i32,
) -> gtk::Overlay {
    let frame = gtk::Overlay::new();
    frame.add_css_class("okp-media-thumb");
    frame.set_overflow(gtk::Overflow::Hidden);
    frame.set_size_request(width, height);
    frame.set_halign(gtk::Align::Start);
    frame.set_valign(gtk::Align::Center);
    frame.set_hexpand(false);
    frame.set_vexpand(false);

    let is_audio = okp_core::poster_frame::classify_source(&item.path)
        == okp_core::poster_frame::PosterSource::Audio;
    let glyph = gtk::Image::from_icon_name(if !available {
        "okp-dialog-warning-symbolic"
    } else if is_audio {
        "okp-audio-x-generic-symbolic"
    } else {
        "okp-video-x-generic-symbolic"
    });
    glyph.add_css_class("okp-media-thumb-glyph");
    glyph.set_pixel_size((height / 3).clamp(16, 30));
    glyph.set_halign(gtk::Align::Center);
    glyph.set_valign(gtk::Align::Center);
    frame.set_child(Some(&glyph));

    let poster = item
        .poster_path
        .as_deref()
        .map(Path::new)
        .filter(|path| available && path.is_file());
    if let Some(path) = poster {
        let picture = gtk::Picture::for_filename(path);
        picture.add_css_class("okp-media-thumb-picture");
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Cover);
        frame.add_overlay(&picture);
        frame.set_measure_overlay(&picture, false);
        frame.add_css_class("has-art");
    } else {
        frame.add_css_class(if !available {
            "is-missing"
        } else if is_audio {
            "is-audio"
        } else {
            "is-video"
        });
    }
    if available
        && item.state_kind == HistoryStateKind::Progress
        && (0.01..0.96).contains(&item.progress)
    {
        let progress = gtk::ProgressBar::new();
        progress.add_css_class("okp-media-thumb-progress");
        progress.set_fraction(item.progress);
        progress.set_valign(gtk::Align::End);
        progress.set_halign(gtk::Align::Fill);
        frame.add_overlay(&progress);
        frame.set_measure_overlay(&progress, false);
    }
    frame
}

/// How far along an item is, in the words every surface uses for it.
pub(crate) fn media_state_text(item: &HistoryItem, available: bool) -> String {
    if !available {
        return "Missing".to_owned();
    }
    match item.state_kind {
        HistoryStateKind::Finished => "Finished".to_owned(),
        HistoryStateKind::Barely => String::new(),
        HistoryStateKind::Progress => {
            let label = item.state_label.trim();
            if label.eq_ignore_ascii_case("duration unknown") || label == "0%" {
                String::new()
            } else {
                label.to_owned()
            }
        }
    }
}

/// The key of the source the window is playing, for telling the lead apart from history.
pub(crate) fn active_source_key(state: &PlayerState) -> Option<String> {
    state
        .current_file
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned())
        .or_else(|| state.current_url.clone())
}

fn is_active_item(item: &HistoryItem, state: &PlayerState) -> bool {
    item.source()
        .is_current(state.current_file.as_deref(), state.current_url.as_deref())
}

/// Home with something to go back to: the lead, the recent rows, and the Jellyfin rail.
pub(crate) fn home_page(
    surface: EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    items: &[HistoryItem],
) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.add_css_class("okp-home-page");
    content.set_hexpand(true);
    content.set_halign(gtk::Align::Fill);
    content.set_valign(gtk::Align::Start);

    let playing = surface.has_active_media.get();
    let (active, resumable): (Option<usize>, Vec<bool>) = {
        let state = state.borrow();
        (
            playing
                .then(|| items.iter().position(|item| is_active_item(item, &state)))
                .flatten(),
            items
                .iter()
                .map(|item| item.state_kind == HistoryStateKind::Progress)
                .collect(),
        )
    };
    let lead_index = okp_core::shell_layout::home_lead_index(active, &resumable);
    if let Some(lead) = items.get(lead_index) {
        content.append(&home_lead(
            lead,
            active == Some(lead_index),
            surface.clone(),
            parent,
            Rc::clone(&state),
            Rc::clone(&status_toast),
        ));
    }

    let recent =
        okp_core::shell_layout::home_recent_indices(items.len(), lead_index, HOME_RECENT_LIMIT);
    let section = gtk::Box::new(gtk::Orientation::Vertical, 10);
    section.add_css_class("okp-home-section");
    section.set_hexpand(true);
    section.set_visible(!recent.is_empty());

    let heading_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let heading = gtk::Label::new(Some("Recently played"));
    heading.add_css_class("okp-home-section-title");
    heading.set_xalign(0.0);
    heading.set_hexpand(true);
    heading_row.append(&heading);
    let see_all = gtk::Button::with_label("All history");
    see_all.add_css_class("okp-home-section-link");
    see_all.set_has_frame(false);
    see_all.set_valign(gtk::Align::Center);
    {
        let surface = surface.clone();
        let parent = parent.clone();
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        see_all.connect_clicked(move |_| {
            surface.show_history(&parent, Rc::clone(&state), Rc::clone(&status_toast));
        });
    }
    heading_row.append(&see_all);
    section.append(&heading_row);

    let tiles = gtk::FlowBox::new();
    tiles.add_css_class("okp-recent-tiles");
    tiles.set_selection_mode(gtk::SelectionMode::None);
    tiles.set_homogeneous(true);
    tiles.set_min_children_per_line(1);
    tiles.set_max_children_per_line(3);
    tiles.set_column_spacing(10);
    tiles.set_row_spacing(6);
    tiles.set_valign(gtk::Align::Start);
    for index in recent {
        tiles.append(&recent_tile(
            &items[index],
            surface.clone(),
            Rc::clone(&state),
            Rc::clone(&status_toast),
        ));
    }
    // A FlowBox child is focusable on its own; leave focus and activation to the buttons.
    let mut child = tiles.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        widget.set_focusable(false);
    }
    section.append(&tiles);
    content.append(&section);

    let movies_section = gtk::Box::new(gtk::Orientation::Vertical, 12);
    movies_section.add_css_class("okp-home-movies-section");
    movies_section.set_hexpand(true);
    movies_section.set_halign(gtk::Align::Fill);
    movies_section.set_visible(false);
    *surface.home_movies_host.borrow_mut() = Some(movies_section.clone());
    content.append(&movies_section);
    content
}

/// One recent item as a compact row: its picture or glyph, its title on up to two lines,
/// and where it came from with how far along it is.
fn recent_tile(
    item: &HistoryItem,
    surface: EmptySurface,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-recent-tile");
    button.set_has_frame(false);
    button.set_tooltip_text(Some(&okp_core::playlist::history_key_display(&item.path)));

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.append(&media_thumb(
        item,
        true,
        MEDIA_THUMB_WIDTH,
        MEDIA_THUMB_HEIGHT,
    ));
    let text = gtk::Box::new(gtk::Orientation::Vertical, 3);
    text.set_valign(gtk::Align::Center);
    text.set_hexpand(true);
    let title = gtk::Label::new(Some(&item.title));
    title.add_css_class("okp-recent-tile-title");
    title.set_xalign(0.0);
    title.set_width_chars(12);
    title.set_max_width_chars(26);
    title.set_wrap(true);
    title.set_wrap_mode(pango::WrapMode::WordChar);
    title.set_lines(2);
    title.set_ellipsize(pango::EllipsizeMode::End);
    text.append(&title);
    let mut meta_text = humanize_location(&item.path, &item.location);
    let state_text = media_state_text(item, true);
    if !state_text.is_empty() {
        meta_text.push_str("  ·  ");
        meta_text.push_str(&state_text);
    }
    let meta = gtk::Label::new(Some(&meta_text));
    meta.add_css_class("okp-recent-tile-meta");
    meta.set_xalign(0.0);
    meta.set_width_chars(1);
    meta.set_ellipsize(pango::EllipsizeMode::End);
    text.append(&meta);
    row.append(&text);
    button.set_child(Some(&row));

    let source = item.source();
    button.connect_clicked(move |_| {
        if load_history_source(&state, source.clone()) {
            surface.close_browse();
        } else {
            status_toast.show(MISSING_HISTORY_FILE_NOTICE);
        }
    });
    button
}

/// The one thing Home offers to go back to. When it is the video playing in this window
/// the lead says so and returns to it instead of loading it again.
pub(crate) fn home_lead(
    item: &HistoryItem,
    active: bool,
    surface: EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Overlay {
    let lead = gtk::Overlay::new();
    lead.add_css_class("okp-lead");
    if active {
        lead.add_css_class("is-active");
    }
    lead.set_hexpand(true);
    lead.set_halign(gtk::Align::Fill);
    lead.set_overflow(gtk::Overflow::Hidden);

    let is_audio = okp_core::poster_frame::classify_source(&item.path)
        == okp_core::poster_frame::PosterSource::Audio;
    let poster = item
        .poster_path
        .as_deref()
        .map(Path::new)
        .filter(|path| path.is_file());

    let backdrop = gtk::Box::new(gtk::Orientation::Vertical, 0);
    backdrop.add_css_class("okp-lead-backdrop");
    backdrop.set_hexpand(true);
    lead.set_child(Some(&backdrop));
    if let Some(path) = poster {
        // The same picture, out of focus, tints the band behind the sharp card.
        let ambient = gtk::Picture::for_filename(path);
        ambient.add_css_class("okp-lead-ambient");
        ambient.set_can_target(false);
        ambient.set_can_shrink(true);
        ambient.set_content_fit(gtk::ContentFit::Cover);
        lead.add_overlay(&ambient);
        lead.set_measure_overlay(&ambient, false);
        lead.add_css_class("has-art");
    }
    let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
    scrim.add_css_class("okp-lead-scrim");
    scrim.set_can_target(false);
    lead.add_overlay(&scrim);
    lead.set_measure_overlay(&scrim, false);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 28);
    row.add_css_class("okp-lead-row");
    row.set_valign(gtk::Align::Center);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 7);
    body.add_css_class("okp-lead-text");
    body.set_hexpand(true);
    body.set_valign(gtk::Align::Center);

    let eyebrow_text = if active {
        "NOW PLAYING"
    } else {
        match (item.state_kind, is_audio) {
            (HistoryStateKind::Progress, true) => "CONTINUE LISTENING",
            (HistoryStateKind::Progress, false) => "CONTINUE WATCHING",
            _ => "RECENTLY PLAYED",
        }
    };
    let eyebrow = gtk::Label::new(Some(eyebrow_text));
    eyebrow.add_css_class("okp-lead-eyebrow");
    eyebrow.set_xalign(0.0);
    body.append(&eyebrow);

    let title = gtk::Label::new(Some(&item.title));
    title.add_css_class("okp-lead-title");
    title.set_tooltip_text(Some(&item.title));
    title.set_xalign(0.0);
    title.set_width_chars(10);
    title.set_max_width_chars(36);
    title.set_wrap(true);
    title.set_wrap_mode(pango::WrapMode::WordChar);
    title.set_lines(2);
    title.set_ellipsize(pango::EllipsizeMode::End);
    body.append(&title);

    let source_label = humanize_location(&item.path, &item.location);
    let meta_text = if item.duration.is_finite() && item.duration > 0.0 {
        format!(
            "{source_label}  ·  {}",
            okp_core::recents_shelf::runtime_label(item.duration)
        )
    } else {
        source_label
    };
    let meta = gtk::Label::new(Some(&meta_text));
    meta.add_css_class("okp-lead-meta");
    meta.set_xalign(0.0);
    meta.set_width_chars(1);
    meta.set_ellipsize(pango::EllipsizeMode::End);
    body.append(&meta);

    let state_text = media_state_text(item, true);
    let show_progress = item.state_kind == HistoryStateKind::Progress
        && item.progress > 0.01
        && item.progress < 0.96;
    if show_progress || !state_text.is_empty() {
        let progress_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        progress_row.add_css_class("okp-lead-progress-row");
        if show_progress {
            let progress = gtk::ProgressBar::new();
            progress.add_css_class("okp-lead-progress");
            progress.set_size_request(200, -1);
            progress.set_fraction(item.progress);
            progress.set_valign(gtk::Align::Center);
            progress_row.append(&progress);
        }
        if !state_text.is_empty() {
            let state_label = gtk::Label::new(Some(&state_text));
            state_label.add_css_class("okp-lead-state");
            state_label.set_xalign(0.0);
            progress_row.append(&state_label);
        }
        body.append(&progress_row);
    }

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.add_css_class("okp-lead-actions");
    let primary = if active {
        icon_text_button("okp-view-fullscreen-symbolic", "Return to video")
    } else {
        icon_text_button(
            "okp-media-playback-start-symbolic",
            home_hero_action_label(item.state_kind),
        )
    };
    primary.add_css_class("okp-lead-primary");
    primary.set_tooltip_text(Some(&okp_core::playlist::history_key_display(&item.path)));
    {
        let source = item.source();
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        let surface = surface.clone();
        primary.connect_clicked(move |_| {
            if active {
                // It is already loaded: show it, where it is, without a reload.
                surface.close_browse();
            } else if load_history_source(&state, source.clone()) {
                surface.close_browse();
            } else {
                status_toast.show(MISSING_HISTORY_FILE_NOTICE);
            }
        });
    }
    actions.append(&primary);

    let more_button = gtk::MenuButton::builder()
        .icon_name("okp-view-more-symbolic")
        .build();
    more_button.add_css_class("okp-lead-more");
    more_button.set_has_frame(false);
    more_button.set_valign(gtk::Align::Center);
    more_button.set_tooltip_text(Some("Details and actions"));
    let more_popover = gtk::Popover::new();
    more_popover.add_css_class("okp-browse-popover");
    more_popover.set_has_arrow(false);
    let more_list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    more_list.add_css_class("okp-history-actions-popover");
    let detail_title = gtk::Label::new(Some(&item.title));
    detail_title.add_css_class("okp-lead-detail-title");
    detail_title.set_xalign(0.0);
    detail_title.set_max_width_chars(40);
    detail_title.set_ellipsize(pango::EllipsizeMode::End);
    more_list.append(&detail_title);
    let detail_path = gtk::Label::new(Some(&okp_core::playlist::history_key_display(&item.path)));
    detail_path.add_css_class("okp-lead-detail-path");
    detail_path.set_xalign(0.0);
    detail_path.set_max_width_chars(46);
    detail_path.set_ellipsize(pango::EllipsizeMode::Middle);
    more_list.append(&detail_path);
    more_list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let show_in_history =
        history_action_button("okp-document-open-recent-symbolic", "Show in History");
    {
        let surface = surface.clone();
        let parent = parent.clone();
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        let popover = more_popover.clone();
        show_in_history.connect_clicked(move |_| {
            popover.popdown();
            surface.show_history(&parent, Rc::clone(&state), Rc::clone(&status_toast));
        });
    }
    more_list.append(&show_in_history);
    let remove = history_action_button("okp-list-remove-symbolic", "Remove from history");
    {
        let surface = surface.clone();
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        let source = item.source();
        let popover = more_popover.clone();
        remove.connect_clicked(move |_| {
            popover.popdown();
            remove_history_source(&surface, &state, &status_toast, &source);
        });
    }
    more_list.append(&remove);
    more_popover.set_child(Some(&more_list));
    more_button.set_popover(Some(&more_popover));
    actions.append(&more_button);
    body.append(&actions);
    row.append(&body);

    let art = gtk::Overlay::new();
    art.add_css_class("okp-lead-art");
    art.set_overflow(gtk::Overflow::Hidden);
    art.set_halign(gtk::Align::End);
    art.set_valign(gtk::Align::Center);
    art.set_hexpand(false);
    art.set_visible(false);
    if let Some(path) = poster {
        let picture = gtk::Picture::for_filename(path);
        picture.add_css_class("okp-lead-art-picture");
        picture.set_can_target(false);
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Cover);
        art.set_child(Some(&picture));
    }
    row.append(&art);
    lead.add_overlay(&row);
    lead.set_measure_overlay(&row, true);

    // The band's height follows the window, never the artwork: a poster that arrives late
    // appears in its place without moving the rows below it.
    let has_art = poster.is_some();
    let fit = {
        let backdrop = backdrop.clone();
        let art = art.clone();
        let parent = parent.downgrade();
        move |content_width: i32| {
            let window_height = parent.upgrade().map_or(0, |window| {
                if window.height() > 0 {
                    window.height()
                } else {
                    window.default_height()
                }
            });
            let layout = okp_core::shell_layout::home_hero_layout(content_width, window_height);
            if backdrop.height_request() != layout.height {
                backdrop.set_size_request(-1, layout.height);
            }
            let show_art = has_art && layout.art_width > 0;
            if show_art
                && (art.width_request() != layout.art_width
                    || art.height_request() != layout.art_height)
            {
                art.set_size_request(layout.art_width, layout.art_height);
            }
            if art.is_visible() != show_art {
                art.set_visible(show_art);
            }
        }
    };
    let initial_width = if parent.width() > 0 {
        parent.width()
    } else {
        parent.default_width()
    };
    fit(initial_width);
    lead.connect_map(move |lead| {
        let Some(page) = lead
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
        else {
            return;
        };
        if page.width() > 0 {
            fit(page.width());
        }
        let fit = fit.clone();
        page.hadjustment()
            .connect_page_size_notify(move |adjustment| {
                let width = adjustment.page_size() as i32;
                if width > 0 {
                    fit(width);
                }
            });
    });
    lead
}

/// An empty Home: one place to drop or open something, and the libraries beside it.
pub(crate) fn start_page(
    surface: EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 22);
    page.add_css_class("okp-start");
    page.set_hexpand(true);
    page.set_valign(gtk::Align::Center);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 18);
    row.add_css_class("okp-start-row");

    let drop = gtk::Box::new(gtk::Orientation::Vertical, 0);
    drop.add_css_class("okp-start-drop");
    drop.set_hexpand(true);
    let mark = launcher_brand_tile(44, "okp-start-mark");
    mark.set_halign(gtk::Align::Start);
    drop.append(&mark);
    let title = gtk::Label::new(Some("Play something"));
    title.add_css_class("okp-start-title");
    title.set_xalign(0.0);
    reflowing_copy(&title);
    drop.append(&title);
    let copy = gtk::Label::new(Some(
        "Drop a video, a song or a folder anywhere in this window, or open one.",
    ));
    copy.add_css_class("okp-start-copy");
    copy.set_xalign(0.0);
    reflowing_copy(&copy);
    drop.append(&copy);

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    buttons.add_css_class("okp-start-buttons");
    let open_file = icon_text_button("okp-document-open-symbolic", "Open file…");
    open_file.add_css_class("okp-start-primary");
    open_file.set_tooltip_text(Some("Open a video, music or a folder (O)"));
    {
        let parent = parent.clone();
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        open_file.connect_clicked(move |_| {
            open_media_dialog(&parent, Rc::clone(&state), Rc::clone(&status_toast));
        });
    }
    buttons.append(&open_file);
    let open_link = icon_text_button("okp-insert-link-symbolic", "Open link…");
    open_link.add_css_class("okp-start-secondary");
    open_link.set_tooltip_text(Some("Play a YouTube link or any stream URL (U)"));
    {
        let parent = parent.clone();
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        open_link.connect_clicked(move |_| {
            open_url_dialog(&parent, Rc::clone(&state), Rc::clone(&status_toast));
        });
    }
    buttons.append(&open_link);
    drop.append(&buttons);
    row.append(&drop);

    let libraries = gtk::Box::new(gtk::Orientation::Vertical, 6);
    libraries.add_css_class("okp-start-libraries");
    libraries.set_valign(gtk::Align::Center);
    let caption = gtk::Label::new(Some("LIBRARIES"));
    caption.add_css_class("okp-start-caption");
    caption.set_xalign(0.0);
    libraries.append(&caption);
    let has_jellyfin = crate::jellyfin_view::LibrarySurface::has_saved_session();
    let music_row = start_library_row(
        "okp-audio-x-generic-symbolic",
        "Music",
        "Albums on this device and Jellyfin",
    );
    {
        let surface = surface.clone();
        music_row.connect_clicked(move |_| surface.show_music());
    }
    libraries.append(&music_row);
    let jellyfin_row = start_library_row(
        "okp-network-server-symbolic",
        "Jellyfin",
        if has_jellyfin {
            "Movies, shows and music"
        } else {
            "Connect your media server"
        },
    );
    {
        let surface = surface.clone();
        jellyfin_row.connect_clicked(move |_| surface.show_library());
    }
    libraries.append(&jellyfin_row);
    row.append(&libraries);
    page.append(&row);

    let keys = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    keys.add_css_class("okp-start-keys");
    keys.set_halign(gtk::Align::Start);
    for (key, action) in [
        ("O", "Open file"),
        ("U", "Open link"),
        ("Space", "Play or pause"),
        ("F", "Fullscreen"),
    ] {
        let hint = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let cap = gtk::Label::new(Some(key));
        cap.add_css_class("okp-start-key");
        hint.append(&cap);
        let what = gtk::Label::new(Some(action));
        what.add_css_class("okp-start-key-action");
        hint.append(&what);
        keys.append(&hint);
    }
    page.append(&keys);

    // Films from a connected library are worth more than white space on a first run.
    let movies_section = gtk::Box::new(gtk::Orientation::Vertical, 12);
    movies_section.add_css_class("okp-home-movies-section");
    movies_section.add_css_class("okp-start-movies");
    movies_section.set_hexpand(true);
    movies_section.set_visible(false);
    *surface.home_movies_host.borrow_mut() = Some(movies_section.clone());
    page.append(&movies_section);

    // The libraries sit beside the drop target while both fit, below it when they do not;
    // a wide page keeps the block to a readable measure.
    let fit = {
        let page = page.clone();
        let row = row.clone();
        let keys = keys.clone();
        move |content_width: i32| {
            let side_by_side = okp_core::shell_layout::start_page_side_by_side(content_width);
            let orientation = if side_by_side {
                gtk::Orientation::Horizontal
            } else {
                gtk::Orientation::Vertical
            };
            if row.orientation() != orientation {
                row.set_orientation(orientation);
            }
            let margin = okp_core::shell_layout::start_page_margin(content_width);
            if page.margin_start() != margin {
                page.set_margin_start(margin);
                page.set_margin_end(margin);
            }
            let show_keys = content_width >= 560;
            if keys.is_visible() != show_keys {
                keys.set_visible(show_keys);
            }
        }
    };
    let initial_width = if parent.width() > 0 {
        parent.width()
    } else {
        parent.default_width()
    };
    fit(initial_width);
    page.connect_map(move |page| {
        let Some(scroller) = page
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
        else {
            return;
        };
        if scroller.width() > 0 {
            fit(scroller.width());
        }
        let fit = fit.clone();
        scroller
            .hadjustment()
            .connect_page_size_notify(move |adjustment| {
                let width = adjustment.page_size() as i32;
                if width > 0 {
                    fit(width);
                }
            });
    });
    page
}

fn start_library_row(icon_name: &str, title: &str, detail: &str) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-start-library");
    button.set_has_frame(false);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    badge.add_css_class("okp-start-library-icon");
    badge.set_size_request(36, 36);
    badge.set_valign(gtk::Align::Center);
    badge.set_hexpand(false);
    badge.set_vexpand(false);
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(17);
    icon.set_hexpand(true);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
    badge.append(&icon);
    row.append(&badge);
    let words = gtk::Box::new(gtk::Orientation::Vertical, 2);
    words.set_valign(gtk::Align::Center);
    words.set_hexpand(true);
    let heading = gtk::Label::new(Some(title));
    heading.add_css_class("okp-start-library-title");
    heading.set_xalign(0.0);
    words.append(&heading);
    let sub = gtk::Label::new(Some(detail));
    sub.add_css_class("okp-start-library-detail");
    sub.set_xalign(0.0);
    sub.set_wrap(true);
    sub.set_wrap_mode(pango::WrapMode::WordChar);
    sub.set_width_chars(16);
    sub.set_max_width_chars(30);
    words.append(&sub);
    row.append(&words);
    let chevron = gtk::Image::from_icon_name("okp-go-next-symbolic");
    chevron.add_css_class("okp-start-library-chevron");
    chevron.set_pixel_size(14);
    chevron.set_valign(gtk::Align::Center);
    row.append(&chevron);
    button.set_child(Some(&row));
    button
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: HistoryStateKind, label: &str) -> HistoryItem {
        let mut item = crate::tests::recents_fixture_item("Episode", "Videos");
        item.state_kind = kind;
        item.state_label = label.to_owned();
        item
    }

    #[test]
    fn every_surface_names_a_state_the_same_way() {
        let progress = item(HistoryStateKind::Progress, "59m left");
        assert_eq!(media_state_text(&progress, true), "59m left");
        assert_eq!(media_state_text(&progress, false), "Missing");
        assert_eq!(
            media_state_text(&item(HistoryStateKind::Finished, "Finished"), true),
            "Finished"
        );
        // A row never prints a state it does not know.
        for unknown in ["Duration unknown", "0%"] {
            assert_eq!(
                media_state_text(&item(HistoryStateKind::Progress, unknown), true),
                ""
            );
        }
        assert_eq!(
            media_state_text(&item(HistoryStateKind::Barely, "1m in"), true),
            ""
        );
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_missing_picture_is_a_glyph_at_the_same_size_as_a_picture() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("frame.png");
            let pixels =
                gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 640, 360)
                    .unwrap();
            pixels.fill(0x4488aaff);
            pixels.savev(&path, "png", &[]).unwrap();

            let mut with_art = item(HistoryStateKind::Progress, "5m left");
            with_art.poster_path = Some(path.to_string_lossy().into_owned());
            let plain = item(HistoryStateKind::Progress, "5m left");
            for (subject, available, class) in [
                (&with_art, true, "has-art"),
                (&plain, true, "is-video"),
                (&plain, false, "is-missing"),
                // Media that is gone shows no frame, even when one is still cached.
                (&with_art, false, "is-missing"),
            ] {
                let thumb = media_thumb(subject, available, MEDIA_THUMB_WIDTH, MEDIA_THUMB_HEIGHT);
                assert!(thumb.has_css_class(class), "{class}");
                let (_, width, _, _) = thumb.measure(gtk::Orientation::Horizontal, -1);
                let (_, height, _, _) = thumb.measure(gtk::Orientation::Vertical, -1);
                assert_eq!((width, height), (MEDIA_THUMB_WIDTH, MEDIA_THUMB_HEIGHT));
            }
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_late_poster_does_not_move_the_rows_under_the_lead() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("frame.png");
            let pixels =
                gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 640, 360)
                    .unwrap();
            pixels.fill(0x4488aaff);
            pixels.savev(&path, "png", &[]).unwrap();
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let toast = Rc::new(StatusToast::new());
            for (width, height) in [(1716, 1080), (960, 540)] {
                let window = gtk::ApplicationWindow::builder()
                    .default_width(width)
                    .default_height(height)
                    .build();
                let surface = build_empty_surface(&window, state.clone(), toast.clone());
                let measure = |poster_path: Option<String>| {
                    let mut subject = item(HistoryStateKind::Progress, "5m left");
                    subject.poster_path = poster_path;
                    let lead = home_lead(
                        &subject,
                        false,
                        surface.clone(),
                        &window,
                        state.clone(),
                        toast.clone(),
                    );
                    lead.measure(gtk::Orientation::Vertical, width).1
                };
                let band = okp_core::shell_layout::home_hero_layout(width, height).height;
                let plain = measure(None);
                assert_eq!(plain, band, "at {width}x{height}");
                assert_eq!(measure(Some(path.to_string_lossy().into_owned())), plain);
                window.close();
            }
        });
    }
}
