use super::*;
use okp_core::description_text::DescriptionPart;

pub(crate) const MEDIA_INFO_IDENTITY_BADGE_SIZE: i32 = 38;
pub(crate) const MEDIA_INFO_IDENTITY_VIEWBOX_SIZE: f64 = 20.0;
pub(crate) const MEDIA_INFO_IDENTITY_RING_RADIUS: f64 = 7.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaInfoTab {
    About,
    Streams,
    Stats,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct YoutubeAboutViewModel {
    pub(crate) title: String,
    pub(crate) site: String,
    pub(crate) page_url: String,
    pub(crate) channel: Option<String>,
    pub(crate) channel_url: Option<String>,
    pub(crate) facts: Vec<(String, String)>,
    pub(crate) categories: Vec<String>,
    pub(crate) tags: Vec<String>,
    pub(crate) description: Vec<DescriptionPart>,
}

impl YoutubeAboutViewModel {
    pub(crate) fn from_sheet(sheet: &MediaInfoSheet) -> Option<Self> {
        let video = sheet.public_page()?;
        let mut facts = Vec::new();
        if let Some(published) = video
            .details
            .published
            .as_deref()
            .and_then(format_youtube_published_date)
        {
            facts.push(("Published".to_owned(), published));
        }
        if let Some(views) = video.details.view_count {
            facts.push(("Views".to_owned(), format_youtube_count(views)));
        }
        if let Some(likes) = video.details.like_count {
            facts.push(("Likes".to_owned(), format_youtube_count(likes)));
        }
        if let Some(duration) = sheet
            .streams
            .iter()
            .find(|section| section.title == "File")
            .and_then(|section| section.rows.iter().find(|row| row.label == "Duration"))
            .map(|row| row.value.trim())
            .filter(|value| !value.is_empty())
        {
            facts.push(("Duration".to_owned(), duration.to_owned()));
        }
        Some(Self {
            title: sheet.title.clone(),
            site: video.site.to_owned(),
            page_url: video.page_url.to_owned(),
            channel: video.details.channel.clone(),
            channel_url: video.details.channel_url.clone(),
            facts,
            categories: video.details.categories.clone(),
            tags: video.details.tags.clone(),
            description: sheet.description_parts.clone(),
        })
    }
}

pub(crate) fn format_youtube_published_date(raw: &str) -> Option<String> {
    let mut parts = raw.trim().split('-');
    let year: u32 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=31).contains(&day) || year < 2005 {
        return None;
    }
    let month_name = match month {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => return None,
    };
    Some(format!("{month_name} {day}, {year:04}"))
}

pub(crate) fn format_youtube_count(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub(crate) fn is_safe_external_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
        && !trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn escape_pango_markup(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// The address a time code has inside the description label. It never leaves
/// the window: only [`description_to_pango_markup`] writes it.
const TIME_LINK: &str = "okp-time:";

/// Draw the session's pieces. Every text is escaped, so nothing in the
/// description is read as markup.
pub(crate) fn description_to_pango_markup(parts: &[DescriptionPart]) -> String {
    parts
        .iter()
        .map(|part| {
            let text = escape_pango_markup(&part.text);
            let target = match (&part.url, part.seconds) {
                (Some(url), _) if is_safe_external_http_url(url) => escape_pango_markup(url),
                (None, Some(seconds)) => format!("{TIME_LINK}{seconds}"),
                _ => return text,
            };
            format!("<a href=\"{target}\">{text}</a>")
        })
        .collect()
}

/// Follow a link of the About tab: seek for a time code, or open the browser.
fn follow_about_link(target: &str, seek: &dyn Fn(u32)) {
    match target.strip_prefix(TIME_LINK) {
        Some(seconds) => {
            if let Ok(seconds) = seconds.parse() {
                seek(seconds);
            }
        }
        None => open_external_http_url(target),
    }
}

/// Seek the video the window was opened for. The window stays open when the
/// player moves on, and its time codes must not move another video.
pub(crate) fn description_seek(
    state: &Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> Rc<dyn Fn(u32)> {
    let shown = state.borrow().current_url.clone();
    let state = Rc::downgrade(state);
    Rc::new(move |seconds| {
        let Some(state) = state.upgrade() else { return };
        if state.borrow().current_url != shown {
            status_toast.show("This video is no longer playing");
        } else if !seek_to_time(&state, f64::from(seconds)) {
            status_toast.show("Could not seek in this video");
        }
    })
}

/// The length time codes are checked against: none for a live stream.
fn description_length(state: &PlayerState) -> Option<f64> {
    let playback = state.mpv.as_ref()?.observed_playback_state();
    playback
        .duration
        .filter(|_| playback.seekable != Some(false))
}

pub(crate) fn open_external_http_url(url: &str) {
    if !is_safe_external_http_url(url) {
        return;
    }
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

pub(crate) fn open_media_info_window(
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    if present_existing_companion_window(state, CompanionWindowKind::MediaInfo) {
        return;
    }

    let shown = {
        let state = state.borrow();
        let Some(mpv) = state.mpv.as_ref() else {
            return;
        };
        let item = current_history_source(&state);
        // An engine that is still loading tells of itself only.
        let info = mpv.observed_media_info().filter(|info| {
            !info.tracks.is_empty() || info.sections.iter().any(|it| it.title != "Playback")
        });
        info.map(|info| (item, ShownInfo::of(&state, info)))
    };

    match shown {
        Some((item, shown)) => {
            let sheet = shown.sheet();
            let live = item.map(|item| (item, shown));
            show_media_info(parent, state, &sheet, live, status_toast);
        }
        None => {
            status_toast.show("Media information unavailable");
        }
    }
}

#[cfg(test)]
pub(crate) fn media_info_sheet_for_state(
    state: &PlayerState,
    media_info: MediaInfo,
) -> MediaInfoSheet {
    ShownInfo::of(state, media_info).sheet()
}

/// What the window tells of the open item: nothing that a private address or name would give away.
struct ShownInfo {
    info: MediaInfo,
    title: String,
    youtube: Option<okp_core::youtube_access::YoutubeVideo>,
    web_page: Option<okp_core::web_page::WebPage>,
    length: Option<f64>,
}

impl ShownInfo {
    fn of(state: &PlayerState, media_info: MediaInfo) -> Self {
        shown_info(state, media_info)
    }

    fn sheet(&self) -> MediaInfoSheet {
        let mut sheet = media_info_sheet(&self.info, Some(&self.title));
        if self.youtube.is_some() || self.web_page.is_some() {
            sheet.youtube.clone_from(&self.youtube);
            sheet.web_page.clone_from(&self.web_page);
            sheet.describe(self.length);
        }
        sheet
    }

    /// All that the engine tells is of the stream that plays now, which can be another one of the same
    /// item. Only the original load's pending signed metadata may change the displayed title.
    fn follow(&mut self, newer: Self) {
        self.info.sections = newer.info.sections;
        self.info.tracks = newer.info.tracks;
    }
}

fn shown_info(state: &PlayerState, mut media_info: MediaInfo) -> ShownInfo {
    if state.current_file.is_some() {
        if media_info.path.is_none() {
            media_info.path = state
                .current_file
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned());
        }
        return ShownInfo {
            info: media_info,
            title: current_media_title(state),
            youtube: None,
            web_page: None,
            length: None,
        };
    }

    if let Some(url) = state.current_url.as_deref() {
        let youtube = okp_core::youtube_access::YoutubeVideo::from_page(url, None, None).and_then(
            |mut page| {
                if state.replay_engine_path.is_some() {
                    if !state.private_session
                        && let Some(cached) = state.url_resolver.replay_youtube(url)
                    {
                        page.update_details(cached.clone());
                    }
                    // A replay is never resolved: this is what the window fetched.
                    if let Some(fetched) = state.resolved_youtube.clone() {
                        page.update_details(fetched);
                    }
                    Some(page)
                } else {
                    state
                        .resolved_youtube
                        .as_ref()
                        .filter(|video| video.page_url == page.page_url)
                        .cloned()
                }
            },
        );
        let web_page = okp_core::web_page::WebPage::from_page(url).and_then(|page| {
            if state.replay_engine_path.is_some() {
                let cached = (!state.private_session)
                    .then(|| state.url_resolver.replay_web_page(url))
                    .flatten();
                return Some(cached.cloned().unwrap_or(page));
            }
            state
                .resolved_web_page
                .clone()
                .filter(|resolved| resolved.page_url == page.page_url)
        });
        media_info.path = youtube
            .as_ref()
            .map(|video| video.page_url.clone())
            .or_else(|| web_page.as_ref().map(|page| page.page_url.clone()));
        okp_session::media_info::remove_network_addresses(&mut media_info);
        let fallback = if youtube.is_some() {
            "YouTube"
        } else {
            web_page
                .as_ref()
                .map_or("Network media", |page| page.site.as_str())
        };
        let playlist_title = state
            .playlist
            .entry_title(&PlaylistItem::Url(url.to_owned()));
        let engine_title = (!media_info.title.is_empty()).then_some(media_info.title.as_str());
        let name = state
            .resolved_url_title
            .as_deref()
            .or(playlist_title.as_deref())
            .or(engine_title)
            .filter(|text| !okp_session::media_info::is_address(text));
        let title = if youtube.is_some() && state.engine_title_is_display_only {
            current_media_title(state)
        } else {
            okp_core::nfo_metadata::display_title(None, name, fallback)
        };
        return ShownInfo {
            info: media_info,
            title,
            youtube,
            web_page,
            length: description_length(state),
        };
    }

    ShownInfo {
        info: media_info,
        title: current_media_title(state),
        youtube: None,
        web_page: None,
        length: None,
    }
}

/// The session's projection of `media_info` for this window (#993): the shell only
/// supplies what it knows about the item and the platform.
pub(crate) fn media_info_sheet(
    media_info: &MediaInfo,
    display_title: Option<&str>,
) -> MediaInfoSheet {
    let app_build = format!("{APP_BUILD_VERSION} ({APP_BUILD_SHA})");
    MediaInfoSheet::from_input(&MediaInfoInput {
        info: media_info,
        display_title,
        hdr_handling: Some(video::HDR_HANDLING.diagnostic_label()),
        app_build: &app_build,
        platform: "Linux GTK4 / libmpv",
    })
}

/// The name of a Media Information window about a title of the Jellyfin library.
const LIBRARY_TITLE: &str = "okp-library-title";

/// The library is hidden or left: nothing goes on naming a title of it.
pub(crate) fn close_library_media_info(state: &Rc<RefCell<PlayerState>>) {
    let window = existing_companion_window(state, CompanionWindowKind::MediaInfo);
    if let Some(window) = window.filter(|window| window.widget_name() == LIBRARY_TITLE) {
        window.close();
    }
}

pub(crate) fn show_media_info_window(
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    sheet: &MediaInfoSheet,
    status_toast: Rc<StatusToast>,
) {
    show_media_info(parent, state, sheet, None, status_toast);
}

/// `live`: what the window is about, when its numbers follow playback.
fn show_media_info(
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    sheet: &MediaInfoSheet,
    live: Option<(PlaylistItem, ShownInfo)>,
    status_toast: Rc<StatusToast>,
) {
    if present_existing_companion_window(state, CompanionWindowKind::MediaInfo) {
        return;
    }
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
        // The sheet the window renders, for Xvfb smokes.
        if let Ok(json) = serde_json::to_string(sheet) {
            eprintln!("interaction: media-info-sheet={json}");
        }
    }

    let window = build_companion_window(
        parent,
        state,
        CompanionWindowKind::MediaInfo,
        "Media Information",
    );
    window.add_css_class("okp-media-info-window");
    let open = state.borrow().current_url.clone();
    if open.is_some_and(|open| okp_core::jellyfin::is_direct_play(&open)) {
        window.set_widget_name(LIBRARY_TITLE);
    }
    apply_settings_window_theme(&window, &state.borrow().settings);
    watch_system_settings_theme(&window, Rc::clone(state));

    let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
    card.add_css_class("okp-media-info-card");
    card.set_halign(gtk::Align::Fill);
    card.set_valign(gtk::Align::Fill);
    card.set_hexpand(true);
    card.set_vexpand(true);
    card.set_overflow(gtk::Overflow::Hidden);

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 13);
    header.add_css_class("okp-media-info-header");

    header.append(&media_info_identity());

    let heading = gtk::Box::new(gtk::Orientation::Vertical, 1);
    heading.set_hexpand(true);
    heading.set_valign(gtk::Align::Center);
    let title = gtk::Label::new(Some("Media information"));
    title.add_css_class("okp-media-info-title");
    title.set_xalign(0.0);
    heading.append(&title);
    let subtitle = gtk::Label::new(Some(&sheet.title));
    subtitle.add_css_class("okp-media-info-subtitle");
    subtitle.set_xalign(0.0);
    subtitle.set_hexpand(true);
    subtitle.set_width_chars(1);
    subtitle.set_ellipsize(pango::EllipsizeMode::Middle);
    heading.append(&subtitle);
    header.append(&heading);

    let close_button = gtk::Button::new();
    close_button.add_css_class("okp-media-info-close");
    close_button.set_has_frame(false);
    close_button.set_tooltip_text(Some("Close Media Information"));
    close_button.set_child(Some(&gtk::Image::from_icon_name(
        "okp-window-close-symbolic",
    )));
    header.append(&close_button);
    card.append(&header);

    let about_model = YoutubeAboutViewModel::from_sheet(sheet);
    let has_about = about_model.is_some();

    let tab_strip = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    tab_strip.add_css_class("okp-media-info-tab-strip");
    tab_strip.set_halign(gtk::Align::Start);
    tab_strip.set_size_request(if has_about { 360 } else { 280 }, -1);
    let about_button = has_about.then(|| {
        let button = media_info_tab_button("About");
        tab_strip.append(&button);
        button
    });
    let streams_button = media_info_tab_button("Streams");
    let stats_button = media_info_tab_button("Stats for nerds");
    tab_strip.append(&streams_button);
    tab_strip.append(&stats_button);
    let tab_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    tab_row.add_css_class("okp-media-info-tabs");
    tab_row.append(&tab_strip);
    card.append(&tab_row);

    let seek = description_seek(state, Rc::clone(&status_toast));
    let about_scroller = about_model.as_ref().map(|about| {
        let missing =
            sheet.youtube.is_some() && (about.description.is_empty() || about.channel.is_none());
        let scroller = media_info_scroller(&media_info_about_content(
            about,
            missing.then_some("Loading…"),
            Rc::clone(&status_toast),
            Rc::clone(&seek),
            Some(&subtitle),
        ));
        if missing {
            load_youtube_page(
                &scroller,
                state,
                sheet,
                Rc::clone(&status_toast),
                okp_core::youtube_direct_signed::fetch_watch_page,
                Some(&subtitle),
            );
        }
        scroller
    });
    let streams_scroller = media_info_scroller(&media_info_streams_content(sheet));
    let statistics = StatisticsView::new(sheet);
    let stats_scroller = media_info_scroller(&statistics.content);
    let stack = gtk::Stack::new();
    stack.add_css_class("okp-media-info-stack");
    stack.set_hexpand(true);
    stack.set_vexpand(true);
    stack.set_hhomogeneous(true);
    stack.set_vhomogeneous(false);
    stack.set_transition_type(gtk::StackTransitionType::None);
    if let Some(scroller) = about_scroller.as_ref() {
        stack.add_named(scroller, Some("about"));
    }
    stack.add_named(&streams_scroller, Some("streams"));
    stack.add_named(&stats_scroller, Some("stats"));
    card.append(&stack);

    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    footer.add_css_class("okp-media-info-footer");
    let path_label = gtk::Label::new(sheet.path.as_deref());
    path_label.add_css_class("okp-media-info-path");
    path_label.set_xalign(0.0);
    path_label.set_hexpand(true);
    path_label.set_width_chars(1);
    path_label.set_ellipsize(pango::EllipsizeMode::Middle);
    path_label.set_selectable(true);
    path_label.set_tooltip_text(sheet.path.as_deref());
    footer.append(&path_label);

    if let Some(about) = about_model.as_ref() {
        let open_button = media_info_action_button("Open in Browser", "okp-insert-link-symbolic");
        open_button.add_css_class("okp-media-info-open-browser");
        open_button.set_tooltip_text(Some(&format!(
            "Open this video on {} in the default browser",
            about.site
        )));
        let page_url = about.page_url.clone();
        open_button.connect_clicked(move |_| {
            open_external_http_url(&page_url);
        });
        footer.append(&open_button);
    }

    let copy_button = media_info_action_button("Copy all", "okp-edit-copy-symbolic");
    copy_button.add_css_class("okp-media-info-copy");
    let current_tab = Rc::new(Cell::new(media_info_initial_tab(has_about)));
    let live = live.map(|(item, shown)| {
        Rc::new(LiveInfo {
            window: window.downgrade(),
            state: Rc::downgrade(state),
            item,
            signed_open: {
                let player = state.borrow();
                player
                    .pending_signed_metadata
                    .is_some()
                    .then(|| crate::playlist_ops::signed_metadata_load(&player))
            }
            .into(),
            subtitle,
            shown: RefCell::new(shown),
            tab: Rc::clone(&current_tab),
            asked: Cell::new(None),
            taken: RefCell::default(),
            statistics,
            streams: streams_scroller.clone(),
        })
    });
    if let Some(live) = &live {
        live.follow();
    }
    let copy_text = sheet.clipboard_text.clone();
    let copy_toast = Rc::clone(&status_toast);
    copy_button.connect_clicked(move |_| {
        let toast = Rc::clone(&copy_toast);
        let copy = move |text: &str| {
            if let Some(display) = gdk::Display::default() {
                display.clipboard().set_text(text);
                toast.show("Media information copied");
            }
        };
        match &live {
            Some(live) => live.with_the_latest(copy),
            None => copy(&copy_text),
        }
    });
    footer.append(&copy_button);

    let done_button = gtk::Button::with_label("Done");
    done_button.add_css_class("okp-media-info-done");
    done_button.set_has_frame(false);
    footer.append(&done_button);
    card.append(&footer);
    let close_window = window.clone();
    close_button.connect_clicked(move |_| close_window.close());
    let done_window = window.clone();
    done_button.connect_clicked(move |_| done_window.close());

    set_media_info_tab(
        current_tab.get(),
        &stack,
        about_button.as_ref(),
        &streams_button,
        &stats_button,
    );
    if let Some(about_btn) = about_button.as_ref() {
        let tab_state = Rc::clone(&current_tab);
        let tab_stack = stack.clone();
        let tab_about = about_button.clone();
        let tab_streams = streams_button.clone();
        let tab_stats = stats_button.clone();
        about_btn.connect_clicked(move |_| {
            tab_state.set(MediaInfoTab::About);
            set_media_info_tab(
                MediaInfoTab::About,
                &tab_stack,
                tab_about.as_ref(),
                &tab_streams,
                &tab_stats,
            );
        });
    }
    let tab_state = Rc::clone(&current_tab);
    let streams_stack = stack.clone();
    let streams_about = about_button.clone();
    let streams_tab = streams_button.clone();
    let streams_peer = stats_button.clone();
    streams_button.connect_clicked(move |_| {
        tab_state.set(MediaInfoTab::Streams);
        set_media_info_tab(
            MediaInfoTab::Streams,
            &streams_stack,
            streams_about.as_ref(),
            &streams_tab,
            &streams_peer,
        );
    });
    let tab_state = Rc::clone(&current_tab);
    let stats_stack = stack.clone();
    let stats_about = about_button.clone();
    let stats_peer = streams_button.clone();
    let stats_tab = stats_button.clone();
    stats_button.connect_clicked(move |_| {
        tab_state.set(MediaInfoTab::Stats);
        set_media_info_tab(
            MediaInfoTab::Stats,
            &stats_stack,
            stats_about.as_ref(),
            &stats_peer,
            &stats_tab,
        );
    });

    let key_controller = gtk::EventControllerKey::new();
    key_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let close_from_key = window.clone();
    let key_tab_state = Rc::clone(&current_tab);
    let key_stack = stack.clone();
    let key_about = about_button.clone();
    let key_streams = streams_button.clone();
    let key_stats = stats_button.clone();
    track_key_release(&key_controller);
    key_controller.connect_key_pressed(move |controller, key, keycode, modifiers| {
        let repeats = key_repeats(controller, keycode);
        if key == gdk::Key::Escape
            || (key_press(controller, key, keycode, modifiers).key() == Some("i")
                && !modifiers.intersects(
                    gdk::ModifierType::CONTROL_MASK
                        | gdk::ModifierType::ALT_MASK
                        | gdk::ModifierType::SUPER_MASK,
                ))
        {
            // The key that opened this window still repeats while it is held.
            if !repeats {
                close_from_key.close();
            }
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::Left || key == gdk::Key::Right {
            let order: &[MediaInfoTab] = if key_about.is_some() {
                &[
                    MediaInfoTab::About,
                    MediaInfoTab::Streams,
                    MediaInfoTab::Stats,
                ]
            } else {
                &[MediaInfoTab::Streams, MediaInfoTab::Stats]
            };
            let pos = order
                .iter()
                .position(|tab| *tab == key_tab_state.get())
                .unwrap_or(0);
            let next_pos = if key == gdk::Key::Left {
                pos.saturating_sub(1)
            } else {
                (pos + 1).min(order.len() - 1)
            };
            let tab = order[next_pos];
            key_tab_state.set(tab);
            set_media_info_tab(
                tab,
                &key_stack,
                key_about.as_ref(),
                &key_streams,
                &key_stats,
            );
            match tab {
                MediaInfoTab::About => {
                    if let Some(btn) = key_about.as_ref() {
                        btn.grab_focus();
                    }
                }
                MediaInfoTab::Streams => {
                    key_streams.grab_focus();
                }
                MediaInfoTab::Stats => {
                    key_stats.grab_focus();
                }
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    window.add_controller(key_controller);

    let window_overlay = gtk::Overlay::new();
    window_overlay.set_child(Some(&card));
    let drag_layer = captionless_window_drag_layer(&window);
    drag_layer.set_margin_end(42);
    window_overlay.add_overlay(&drag_layer);
    add_companion_window_resize_zones(&window_overlay, &window);
    window.set_child(Some(&window_overlay));
    connect_companion_play_pause_space(&window, Rc::clone(state));
    window.present();
    match current_tab.get() {
        MediaInfoTab::About => {
            if let Some(btn) = about_button.as_ref() {
                btn.grab_focus();
            } else {
                streams_button.grab_focus();
            }
        }
        MediaInfoTab::Stats => {
            stats_button.grab_focus();
        }
        MediaInfoTab::Streams => {
            streams_button.grab_focus();
        }
    }

    if env::var_os("OKP_MEDIA_INFO_SCROLL_BOTTOM").is_some() {
        let scroller = match current_tab.get() {
            MediaInfoTab::About => about_scroller.unwrap_or(streams_scroller),
            MediaInfoTab::Stats => stats_scroller,
            MediaInfoTab::Streams => streams_scroller,
        };
        glib::timeout_add_local_once(Duration::from_millis(250), move || {
            let adjustment = scroller.vadjustment();
            adjustment.set_value((adjustment.upper() - adjustment.page_size()).max(0.0));
        });
    }
}

/// Fetch what the open did not bring (the signed-in player reply and a replay
/// from disk have no description) and show it in the window that is open.
pub(crate) fn load_youtube_page(
    scroller: &gtk::ScrolledWindow,
    state: &Rc<RefCell<PlayerState>>,
    sheet: &MediaInfoSheet,
    status_toast: Rc<StatusToast>,
    fetch: fn(&str) -> Option<okp_core::youtube_access::YoutubeVideo>,
    subtitle: Option<&gtk::Label>,
) {
    let Some(page_url) = sheet.youtube.as_ref().map(|video| video.page_url.clone()) else {
        return;
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(fetch(&page_url));
    });
    let scroller = scroller.downgrade();
    let seek = description_seek(state, Rc::clone(&status_toast));
    let state = Rc::downgrade(state);
    let mut sheet = sheet.clone();
    let subtitle = subtitle.map(|label| label.downgrade());
    glib::timeout_add_local(Duration::from_millis(50), move || {
        let Some(scroller) = scroller.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let fetched = match receiver.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
            Ok(fetched) => fetched,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
        };
        let status = fetched
            .is_none()
            .then_some("Could not load the description from YouTube.");
        if let Some(mut page) = fetched
            && let Some(known) = sheet.youtube.take()
        {
            // What the player already knew stays as it was.
            page.update_details(known);
            let mut length = None;
            if let Some(state) = state.upgrade() {
                let mut state = state.borrow_mut();
                let playing = state.current_url.as_deref().and_then(|url| {
                    okp_core::youtube_access::YoutubeVideo::from_page(url, None, None)
                });
                if playing.is_some_and(|playing| playing.page_url == page.page_url) {
                    // The extractor may have finished meanwhile and knows more.
                    if let Some(current) = state.resolved_youtube.take() {
                        page.update_details(current);
                    }
                    state.resolved_youtube = Some(page.clone());
                    length = description_length(&state);
                }
            }
            sheet.youtube = Some(page);
            sheet.describe(length);
        }
        if let Some(about) = YoutubeAboutViewModel::from_sheet(&sheet) {
            scroller.set_child(Some(&media_info_about_content(
                &about,
                status,
                Rc::clone(&status_toast),
                Rc::clone(&seek),
                subtitle.as_ref().and_then(glib::WeakRef::upgrade).as_ref(),
            )));
        }
        glib::ControlFlow::Break
    });
}

fn media_info_identity() -> gtk::DrawingArea {
    let identity = gtk::DrawingArea::new();
    identity.add_css_class("okp-media-info-identity");
    identity.set_size_request(
        MEDIA_INFO_IDENTITY_BADGE_SIZE,
        MEDIA_INFO_IDENTITY_BADGE_SIZE,
    );
    identity.set_halign(gtk::Align::Center);
    identity.set_valign(gtk::Align::Center);
    identity.set_draw_func(draw_media_info_identity);
    identity
}

fn draw_media_info_identity(area: &gtk::DrawingArea, cr: &cairo::Context, width: i32, height: i32) {
    let color = area.color();
    let scale = f64::min(width as f64, height as f64) / MEDIA_INFO_IDENTITY_BADGE_SIZE as f64;
    let rendered_size = MEDIA_INFO_IDENTITY_VIEWBOX_SIZE * scale;
    let _ = cr.save();
    cr.translate(
        (width as f64 - rendered_size) / 2.0,
        (height as f64 - rendered_size) / 2.0,
    );
    cr.scale(scale, scale);
    cr.set_source_rgba(
        color.red().into(),
        color.green().into(),
        color.blue().into(),
        color.alpha().into(),
    );
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);

    cr.set_line_width(1.25);
    cr.arc(
        10.0,
        10.0,
        MEDIA_INFO_IDENTITY_RING_RADIUS,
        0.0,
        std::f64::consts::TAU,
    );
    let _ = cr.stroke();

    cr.arc(10.0, 6.15, 0.8, 0.0, std::f64::consts::TAU);
    let _ = cr.fill();
    cr.set_line_width(1.5);
    cr.move_to(10.0, 9.2);
    cr.line_to(10.0, 13.35);
    let _ = cr.stroke();
    let _ = cr.restore();
}

fn media_info_tab_button(label: &str) -> gtk::Button {
    let button = gtk::Button::with_label(label);
    button.add_css_class("okp-media-info-tab");
    button.set_has_frame(false);
    button.set_hexpand(true);
    button
}

fn set_media_info_tab(
    tab: MediaInfoTab,
    stack: &gtk::Stack,
    about_button: Option<&gtk::Button>,
    streams_button: &gtk::Button,
    stats_button: &gtk::Button,
) {
    let target = match tab {
        MediaInfoTab::About if about_button.is_some() => "about",
        MediaInfoTab::Stats => "stats",
        _ => "streams",
    };
    stack.set_visible_child_name(target);
    if let Some(button) = about_button {
        if target == "about" {
            button.add_css_class("is-active");
        } else {
            button.remove_css_class("is-active");
        }
    }
    if target == "streams" {
        streams_button.add_css_class("is-active");
    } else {
        streams_button.remove_css_class("is-active");
    }
    if target == "stats" {
        stats_button.add_css_class("is-active");
    } else {
        stats_button.remove_css_class("is-active");
    }
}

fn media_info_initial_tab(has_about: bool) -> MediaInfoTab {
    match env::var("OKP_MEDIA_INFO_TAB")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "about" if has_about => MediaInfoTab::About,
        "streams" => MediaInfoTab::Streams,
        "stats" => MediaInfoTab::Stats,
        _ if has_about => MediaInfoTab::About,
        _ => MediaInfoTab::Streams,
    }
}

pub(crate) fn media_info_about_content(
    about: &YoutubeAboutViewModel,
    description_status: Option<&str>,
    status_toast: Rc<StatusToast>,
    seek: Rc<dyn Fn(u32)>,
    subtitle: Option<&gtk::Label>,
) -> gtk::Box {
    let content = media_info_content_box();

    let header_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
    header_card.add_css_class("okp-info-section");
    let title = gtk::Label::new(Some(&about.title));
    if let Some(subtitle) = subtitle {
        subtitle
            .bind_property("label", &title, "label")
            .sync_create()
            .build();
    }
    title.add_css_class("okp-media-info-about-title");
    title.set_xalign(0.0);
    title.set_wrap(true);
    title.set_wrap_mode(pango::WrapMode::WordChar);
    title.set_selectable(true);
    header_card.append(&title);

    if let Some(channel) = about.channel.as_deref() {
        let channel_label = gtk::Label::new(Some(channel));
        channel_label.add_css_class("okp-media-info-about-channel");
        channel_label.set_xalign(0.0);
        channel_label.set_wrap(true);
        channel_label.set_wrap_mode(pango::WrapMode::WordChar);
        channel_label.set_selectable(true);
        if let Some(url) = about.channel_url.as_deref() {
            channel_label.set_markup(&description_to_pango_markup(&[DescriptionPart {
                text: channel.to_owned(),
                seconds: None,
                url: Some(url.to_owned()),
            }]));
            channel_label.set_tooltip_text(Some(url));
            channel_label.connect_activate_link(|_, uri| {
                open_external_http_url(uri);
                glib::Propagation::Stop
            });
        }
        header_card.append(&channel_label);
    }

    let link_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    link_row.add_css_class("okp-media-info-about-link-row");
    let escaped_url = escape_pango_markup(&about.page_url);
    let link_label = gtk::Label::new(None);
    link_label.add_css_class("okp-media-info-about-link");
    link_label.set_xalign(0.0);
    link_label.set_hexpand(true);
    link_label.set_width_chars(1);
    link_label.set_ellipsize(pango::EllipsizeMode::Middle);
    link_label.set_use_markup(true);
    link_label.set_markup(&format!("<a href=\"{escaped_url}\">{escaped_url}</a>"));
    link_label.set_tooltip_text(Some(&about.page_url));
    link_label.connect_activate_link(|_, uri| {
        open_external_http_url(uri);
        glib::Propagation::Stop
    });
    link_row.append(&link_label);

    let copy_link = media_info_action_button("Copy link", "okp-edit-copy-symbolic");
    copy_link.add_css_class("okp-media-info-copy-link");
    let link_to_copy = about.page_url.clone();
    let link_toast = Rc::clone(&status_toast);
    let copied = format!("{} link copied", about.site);
    copy_link.connect_clicked(move |_| {
        if let Some(display) = gdk::Display::default() {
            display.clipboard().set_text(&link_to_copy);
            link_toast.show(&copied);
        }
    });
    link_row.append(&copy_link);
    header_card.append(&link_row);
    content.append(&header_card);

    if !about.facts.is_empty() {
        let section = SheetSection {
            title: "Details".to_owned(),
            rows: about
                .facts
                .iter()
                .map(|(label, value)| okp_session::media_info::SheetRow {
                    label: label.clone(),
                    value: value.clone(),
                    highlight: false,
                })
                .collect(),
        };
        content.append(&media_info_section_widget(&section));
    }

    if !about.categories.is_empty() || !about.tags.is_empty() {
        let meta_card = gtk::Box::new(gtk::Orientation::Vertical, 10);
        meta_card.add_css_class("okp-info-section");
        if !about.categories.is_empty() {
            meta_card.append(&media_info_chip_group("CATEGORY", &about.categories));
        }
        if !about.tags.is_empty() {
            meta_card.append(&media_info_chip_group("TAGS", &about.tags));
        }
        content.append(&meta_card);
    }

    let desc_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
    desc_card.add_css_class("okp-info-section");
    let desc_heading = gtk::Label::new(Some("DESCRIPTION"));
    desc_heading.add_css_class("okp-info-section-title");
    desc_heading.set_xalign(0.0);
    desc_card.append(&desc_heading);
    if !about.description.is_empty() {
        let desc_label = gtk::Label::new(None);
        desc_label.add_css_class("okp-media-info-about-description");
        desc_label.set_xalign(0.0);
        desc_label.set_wrap(true);
        desc_label.set_wrap_mode(pango::WrapMode::WordChar);
        desc_label.set_selectable(true);
        desc_label.set_use_markup(true);
        desc_label.set_markup(&description_to_pango_markup(&about.description));
        desc_label.connect_activate_link(move |_, uri| {
            follow_about_link(uri, &*seek);
            glib::Propagation::Stop
        });
        desc_card.append(&desc_label);
    } else {
        let empty = gtk::Label::new(Some(
            description_status.unwrap_or("No description available."),
        ));
        empty.add_css_class("okp-media-info-empty");
        empty.set_xalign(0.0);
        desc_card.append(&empty);
    }
    content.append(&desc_card);

    content
}

fn media_info_chip_group(title_text: &str, items: &[String]) -> gtk::Box {
    let group = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let title = gtk::Label::new(Some(title_text));
    title.add_css_class("okp-info-section-title");
    title.set_xalign(0.0);
    group.append(&title);

    let flow = gtk::FlowBox::new();
    flow.add_css_class("okp-media-info-chip-flow");
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_homogeneous(false);
    flow.set_column_spacing(6);
    flow.set_row_spacing(6);
    for item in items {
        let chip = gtk::Label::new(Some(item));
        chip.add_css_class("okp-media-info-chip");
        chip.set_selectable(true);
        flow.insert(&chip, -1);
    }
    group.append(&flow);
    group
}

fn media_info_scroller(content: &gtk::Box) -> gtk::ScrolledWindow {
    let scroller = gtk::ScrolledWindow::new();
    scroller.add_css_class("okp-media-info-scroller");
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_propagate_natural_width(false);
    scroller.set_propagate_natural_height(true);
    scroller.set_hexpand(true);
    scroller.set_vexpand(true);
    scroller.set_child(Some(content));
    scroller
}

fn media_info_streams_content(sheet: &MediaInfoSheet) -> gtk::Box {
    let content = media_info_content_box();
    for section in &sheet.streams {
        content.append(&media_info_section_widget(section));
    }
    for group in &sheet.track_groups {
        content.append(&media_info_tracks_section(group));
    }
    if let Some(message) = sheet.streams_empty.as_deref() {
        content.append(&media_info_empty_card(message));
    }
    content
}

/// The tab with the numbers of playback.
struct StatisticsView {
    content: gtk::Box,
    /// Says that the numbers are of something that is not open any more.
    stopped: gtk::Label,
    sections: RefCell<Vec<SheetSection>>,
    /// The value of each row, in the order of `sections`.
    values: RefCell<Vec<gtk::Label>>,
}

impl StatisticsView {
    fn new(sheet: &MediaInfoSheet) -> Self {
        let stopped = gtk::Label::new(Some(
            "These are the last numbers of what was open before. They no longer change.",
        ));
        stopped.add_css_class("okp-media-info-empty");
        stopped.add_css_class("okp-media-info-stopped");
        stopped.set_xalign(0.0);
        stopped.set_wrap(true);
        stopped.set_visible(false);
        let content = media_info_content_box();
        content.append(&stopped);
        let view = Self {
            content,
            stopped,
            sections: RefCell::default(),
            values: RefCell::default(),
        };
        view.fill(sheet);
        view
    }

    fn fill(&self, sheet: &MediaInfoSheet) {
        while let Some(old) = self.stopped.next_sibling() {
            self.content.remove(&old);
        }
        let mut values = Vec::new();
        for section in &sheet.stats {
            let widget = media_info_section_widget(section);
            let rows = widget.last_child().and_then(|grid| grid.first_child());
            for row in std::iter::successors(rows, WidgetExt::next_sibling) {
                let value = row.last_child().and_downcast::<gtk::Label>();
                values.extend(value);
            }
            self.content.append(&widget);
        }
        if let Some(message) = sheet.stats_empty.as_deref() {
            self.content.append(&media_info_empty_card(message));
        }
        self.values.replace(values);
        self.sections.replace(sheet.stats.clone());
    }

    /// Only what has changed: the place in the list and the rows stay as they are.
    fn update(&self, sheet: &MediaInfoSheet) {
        let rows = |sections: &[SheetSection]| -> Vec<_> {
            let all = sections.iter().flat_map(|it| {
                it.rows
                    .iter()
                    .map(|row| (it.title.clone(), row.label.clone()))
            });
            all.collect()
        };
        if rows(&sheet.stats) != rows(&self.sections.borrow()) {
            self.fill(sheet);
            return;
        }
        let new = sheet.stats.iter().flat_map(|section| &section.rows);
        for (label, row) in self.values.borrow().iter().zip(new) {
            if label.text() != row.value {
                label.set_text(&row.value);
            }
        }
        self.sections.replace(sheet.stats.clone());
    }
}

/// An open window whose numbers follow playback (#1782).
struct LiveInfo {
    window: glib::WeakRef<gtk::Window>,
    state: std::rc::Weak<RefCell<PlayerState>>,
    /// The window goes on being about this one.
    item: PlaylistItem,
    signed_open: Cell<Option<okp_session::url_resolve::SignedMetadataLoad>>,
    subtitle: gtk::Label,
    shown: RefCell<ShownInfo>,
    tab: Rc<Cell<MediaInfoTab>>,
    /// The engine was asked for numbers then.
    asked: Cell<Option<Instant>>,
    /// What the engine had told at the last look.
    taken: RefCell<Option<MediaInfo>>,
    statistics: StatisticsView,
    streams: gtk::ScrolledWindow,
}

impl LiveInfo {
    const LOOKS: Duration = Duration::from_millis(250);
    /// Between two samples.
    const PAUSE: Duration = Duration::from_secs(1);
    /// Copy all does not wait longer for an engine that is busy.
    const PATIENCE: Duration = Duration::from_millis(500);

    fn follow(self: &Rc<Self>) {
        let live = Rc::downgrade(self);
        glib::timeout_add_local(Self::LOOKS, move || {
            match live.upgrade().filter(|live| live.is_open()) {
                Some(live) => {
                    live.look();
                    glib::ControlFlow::Continue
                }
                None => glib::ControlFlow::Break,
            }
        });
    }

    fn is_open(&self) -> bool {
        let open = |state| existing_companion_window(&state, CompanionWindowKind::MediaInfo);
        let open = self.state.upgrade().and_then(open);
        open.is_some() && open == self.window.upgrade()
    }

    /// The item is still open, or again under another address.
    fn is_of_the_open_item(&self) -> bool {
        self.state.upgrade().is_some_and(|state| {
            current_history_source(&state.borrow())
                .is_some_and(|open| crate::queue_resume::same_title(&open, &self.item))
        })
    }

    fn is_inspecting(&self) -> bool {
        self.state.upgrade().is_some_and(|state| {
            let state = state.borrow();
            state.mpv.as_ref().is_some_and(Mpv::is_inspecting)
        })
    }

    fn ask(&self) {
        if let Some(state) = self.state.upgrade()
            && let Some(mpv) = &state.borrow().mpv
        {
            let _ = mpv.inspect_media_info();
            self.asked.set(Some(Instant::now()));
        }
    }

    fn look(&self) {
        let ours = self.is_of_the_open_item();
        self.statistics.stopped.set_visible(!ours);
        if !ours {
            return;
        }
        self.take();
        // Only the numbers have to be asked for. The engine tells of new streams by itself.
        let due = self
            .asked
            .get()
            .is_none_or(|at| at.elapsed() >= Self::PAUSE);
        if self.tab.get() == MediaInfoTab::Stats && due && !self.is_inspecting() {
            self.ask();
        }
    }

    /// Show what the engine has told last. It is all of one stream.
    fn take(&self) {
        let Some(state) = self.state.upgrade() else {
            return;
        };
        {
            let player = state.borrow();
            if self.signed_open.get() == Some(crate::playlist_ops::signed_metadata_load(&player))
                && player.pending_signed_metadata.is_none()
                && let Some(title) = &player.resolved_url_title
            {
                self.subtitle.set_text(title);
                self.shown.borrow_mut().title.clone_from(title);
                self.signed_open.set(None);
            }
        }
        let told = state
            .borrow()
            .mpv
            .as_ref()
            .and_then(Mpv::inspected_media_info);
        let Some((entry, info)) = told else { return };
        // An older one is still of what was open before.
        if crate::playlist_ops::is_stale_engine_entry(&state, Some(entry))
            || matches!(&*self.taken.borrow(), Some(taken) if *taken == info)
        {
            return;
        }
        self.taken.replace(Some(info.clone()));
        let newer = ShownInfo::of(&state.borrow(), info);
        let before = self.shown.borrow().sheet();
        self.shown.borrow_mut().follow(newer);
        let sheet = self.shown.borrow().sheet();
        if (&sheet.streams, &sheet.track_groups) != (&before.streams, &before.track_groups) {
            self.streams
                .set_child(Some(&media_info_streams_content(&sheet)));
        }
        self.statistics.update(&sheet);
    }

    /// Give `done` the text with the numbers of this moment, or the last ones of what is not open
    /// any more.
    fn with_the_latest(self: &Rc<Self>, done: impl Fn(&str) + 'static) {
        let live = Rc::clone(self);
        let finish = move || {
            if live.is_of_the_open_item() {
                live.take();
            }
            done(&live.shown.borrow().sheet().clipboard_text);
        };
        if !self.is_of_the_open_item() {
            finish();
            return;
        }
        if !self.is_inspecting() {
            self.ask();
        }
        let (live, since) = (Rc::clone(self), Instant::now());
        glib::timeout_add_local(Duration::from_millis(10), move || {
            if live.is_inspecting() && since.elapsed() < Self::PATIENCE {
                return glib::ControlFlow::Continue;
            }
            finish();
            glib::ControlFlow::Break
        });
    }
}

fn media_info_content_box() -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.add_css_class("okp-media-info-content");
    content
}

fn media_info_empty_card(message: &str) -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
    card.add_css_class("okp-info-section");
    let label = gtk::Label::new(Some(message));
    label.add_css_class("okp-media-info-empty");
    label.set_xalign(0.0);
    card.append(&label);
    card
}

/// Representative Media Information used by the visual smoke hook
/// (`OKP_OPEN_MEDIA_INFO_ON_STARTUP`). It is fixture data for screenshots and
/// tests only; the live modal always renders `Mpv::observed_media_info`.
pub(crate) fn media_info_preview_sample() -> MediaInfo {
    let row = |label: &str, value: &str| InfoRow {
        label: label.to_owned(),
        value: value.to_owned(),
    };
    MediaInfo {
        title: "Blade Runner 2049 (2017) — 2160p HDR".to_owned(),
        path: Some(
            "/media/films/Blade Runner 2049 (2017)/Blade.Runner.2049.2160p.HDR.mkv".to_owned(),
        ),
        sections: vec![
            InfoSection {
                title: "File".to_owned(),
                rows: vec![
                    row("Container", "Matroska (MKV)"),
                    row("Duration", "2:43:31"),
                    row("Size", "24.7 GiB"),
                    row("Overall bitrate", "21.6 Mb/s"),
                ],
            },
            InfoSection {
                title: "Video".to_owned(),
                rows: vec![
                    row("Codec", "HEVC (H.265) Main 10"),
                    row("Resolution", "3840 × 2160"),
                    row("Frame rate", "23.976 fps"),
                    row("Bit depth", "10-bit"),
                    row("Dynamic Range", "HDR (PQ / ST 2084, BT.2020)"),
                    row("Mastering display", "1000 cd/m² peak · 0.005 cd/m² black"),
                ],
            },
            InfoSection {
                title: "Audio".to_owned(),
                rows: vec![
                    row("Codec", "TrueHD + Atmos"),
                    row("Channels", "7.1 (8 ch)"),
                    row("Sample rate", "48.0 kHz"),
                ],
            },
            InfoSection {
                title: "Playback".to_owned(),
                rows: vec![
                    row("Hardware Decode", "vaapi"),
                    row("Video Output", "gpu-next"),
                    row("Scaler", "ewa_lanczossharp"),
                    row("Tone Mapping", "bt.2390"),
                    row("A/V Sync", "+0.003 s"),
                    row("Dropped Frames", "2"),
                    row("Cache", "12.0 s"),
                    row("Display FPS", "59.940 fps"),
                    row("Sync Mode", "display-resample"),
                ],
            },
        ],
        tracks: vec![
            InfoTrack {
                id: 1,
                kind: TrackKind::Audio,
                selected: true,
                external: false,
                default: true,
                title: "English · TrueHD Atmos".to_owned(),
                detail: "7.1 · 48 kHz · default".to_owned(),
            },
            InfoTrack {
                id: 2,
                kind: TrackKind::Audio,
                selected: false,
                external: false,
                default: false,
                title: "English · AC-3 Commentary".to_owned(),
                detail: "2.0 · 48 kHz".to_owned(),
            },
            InfoTrack {
                id: 3,
                kind: TrackKind::Subtitle,
                selected: true,
                external: false,
                default: false,
                title: "English (SDH)".to_owned(),
                detail: "Primary · PGS · Image · embedded".to_owned(),
            },
            InfoTrack {
                id: 4,
                kind: TrackKind::Subtitle,
                selected: true,
                external: true,
                default: false,
                title: "Spanish".to_owned(),
                detail: "Secondary · SubRip (SRT) · external".to_owned(),
            },
        ],
    }
}

pub(crate) fn media_info_preview_from_env() -> MediaInfo {
    match env::var("OKP_MEDIA_INFO_PREVIEW")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "long" => media_info_long_preview_sample(),
        "missing" => media_info_missing_preview_sample(),
        _ => media_info_preview_sample(),
    }
}

fn media_info_long_preview_sample() -> MediaInfo {
    let mut sample = media_info_preview_sample();
    sample.title = "Blade.Runner.2049.2017.Final.Cut.2160p.UHD.BluRay.REMUX.HEVC.TrueHD.Atmos.7.1-Long.Release.Group.mkv".to_owned();
    sample.path = Some(
        "/media/archive/cinema/science-fiction/Blade Runner 2049 (2017)/Final Cut/Blade.Runner.2049.2017.Final.Cut.2160p.UHD.BluRay.REMUX.HEVC.TrueHD.Atmos.7.1-Long.Release.Group.mkv".to_owned(),
    );
    if let Some(video) = sample
        .sections
        .iter_mut()
        .find(|section| section.title == "Video")
    {
        video.rows.push(InfoRow {
            label: "Mastering metadata".to_owned(),
            value: "Display P3 D65 · BT.2020 container · MaxCLL 1000 nits · MaxFALL 400 nits"
                .to_owned(),
        });
        video.rows.push(InfoRow {
            label: "Encoder settings".to_owned(),
            value: "x265 3.5+153 · 10-bit · slow preset · grain retention enabled".to_owned(),
        });
    }
    sample
}

fn media_info_missing_preview_sample() -> MediaInfo {
    MediaInfo {
        title: "Untitled network stream".to_owned(),
        path: None,
        sections: vec![InfoSection {
            title: "File".to_owned(),
            rows: vec![InfoRow {
                label: "Container".to_owned(),
                value: "Unknown".to_owned(),
            }],
        }],
        tracks: Vec::new(),
    }
}

pub(crate) fn media_info_action_button(label: &str, icon_name: &str) -> gtk::Button {
    let button = gtk::Button::new();
    button.set_has_frame(false);

    let content = gtk::Box::new(gtk::Orientation::Horizontal, 7);
    content.set_halign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(14);
    content.append(&icon);
    content.append(&gtk::Label::new(Some(label)));
    button.set_child(Some(&content));

    button
}

pub(crate) fn media_info_section_widget(section: &SheetSection) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.add_css_class("okp-info-section");

    let section_title = section.title.to_uppercase();
    let title = gtk::Label::new(Some(&section_title));
    title.add_css_class("okp-info-section-title");
    title.set_xalign(0.0);
    content.append(&title);

    let grid = gtk::Grid::new();
    grid.add_css_class("okp-media-info-grid");
    grid.set_column_homogeneous(true);
    grid.set_column_spacing(28);
    grid.set_row_spacing(9);
    for (index, row) in section.rows.iter().enumerate() {
        let row_widget = media_info_row(&row.label, &row.value);
        if row.highlight {
            row_widget.add_css_class("is-highlight");
        }
        grid.attach(&row_widget, (index % 2) as i32, (index / 2) as i32, 1, 1);
    }
    content.append(&grid);

    content
}

pub(crate) fn media_info_row(label: &str, value: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("okp-info-row");
    row.set_hexpand(true);

    let label_widget = gtk::Label::new(Some(label));
    label_widget.add_css_class("okp-info-label");
    label_widget.set_xalign(0.0);
    row.append(&label_widget);

    let value_widget = gtk::Label::new(Some(value));
    value_widget.add_css_class("okp-info-value");
    value_widget.set_xalign(1.0);
    value_widget.set_hexpand(true);
    value_widget.set_wrap(true);
    value_widget.set_wrap_mode(pango::WrapMode::WordChar);
    row.append(&value_widget);

    row
}

pub(crate) fn media_info_tracks_section(group: &TrackGroup) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 9);
    content.add_css_class("okp-info-section");

    let title = gtk::Label::new(Some(&group.title.to_uppercase()));
    title.add_css_class("okp-info-section-title");
    title.set_xalign(0.0);
    content.append(&title);

    for track in &group.tracks {
        content.append(&media_info_track_row(track));
    }

    content
}

pub(crate) fn media_info_track_row(track: &TrackRow) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("okp-info-track-row");
    if track.selected {
        row.add_css_class("is-selected");
    }

    let id = gtk::Label::new(Some(&track.id_label));
    id.add_css_class("okp-info-track-kind");
    id.set_xalign(0.0);
    row.append(&id);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 2);
    body.set_hexpand(true);

    let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 7);
    title_row.set_hexpand(true);

    let title = gtk::Label::new(Some(&track.title));
    title.add_css_class("okp-info-track-title");
    title.set_xalign(0.0);
    title.set_ellipsize(pango::EllipsizeMode::End);
    title.set_hexpand(true);
    title_row.append(&title);

    if let Some(badge) = track.badge.as_deref() {
        let current = gtk::Label::new(Some(badge));
        current.add_css_class("okp-info-track-current");
        title_row.append(&current);
    }
    body.append(&title_row);

    if !track.detail.is_empty() {
        let detail = gtk::Label::new(Some(&track.detail));
        detail.add_css_class("okp-info-track-detail");
        detail.set_xalign(0.0);
        detail.set_wrap(true);
        detail.set_wrap_mode(pango::WrapMode::WordChar);
        body.append(&detail);
    }

    row.append(&body);
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{descendants_with_class, on_gtk_thread, settle_main_loop, test_application};

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn the_media_information_badge_is_drawn_without_an_icon_theme() {
        on_gtk_thread(|| {
            let parent = gtk::ApplicationWindow::builder()
                .application(&test_application())
                .build();
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let sheet = media_info_sheet(&media_info_preview_sample(), None);
            show_media_info_window(&parent, &state, &sheet, Rc::new(StatusToast::new()));
            settle_main_loop(20);
            let window = existing_companion_window(&state, CompanionWindowKind::MediaInfo).unwrap();
            let badges = descendants_with_class(window.upcast_ref(), "okp-media-info-identity");
            assert_eq!(badges.len(), 1);
            let badge = &badges[0];
            assert!(badge.is::<gtk::DrawingArea>());
            assert_eq!((badge.width(), badge.height()), (38, 38));
            let picture = gtk::Snapshot::new();
            badge.parent().unwrap().snapshot_child(badge, &picture);
            assert!(picture.to_node().is_some(), "the badge is empty");
            let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 38, 38).unwrap();
            let cr = cairo::Context::new(&surface).unwrap();
            draw_media_info_identity(badge.downcast_ref().unwrap(), &cr, 38, 38);
            drop(cr);
            let stride = surface.stride() as usize;
            let pixels = surface.data().unwrap();
            let inked: Vec<_> = (0..38)
                .filter(|x| (0..38).any(|y| pixels[y * stride + x * 4 + 3] > 0))
                .collect();
            assert_eq!(
                (inked[0], inked[inked.len() - 1]),
                (10, 27),
                "a ring 16 px wide in the middle of the badge"
            );
            close_companion_windows(&state);
            parent.destroy();
        });
    }
}
