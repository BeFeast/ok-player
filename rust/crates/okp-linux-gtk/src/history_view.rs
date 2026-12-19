use super::*;
use okp_core::history_format::{self, HistoryBucket, HistoryStateKind, LocalDateTime};
use okp_core::recents_shelf::{HistoryItem, WelcomeShelf};
use okp_session::history::HistoryPageRow;
use std::time::{SystemTime, UNIX_EPOCH};

const WELCOME_ITEM_LIMIT: usize = 7;
const HISTORY_LOADING_MILLIS: u64 = 180;
const HOME_HERO_HEIGHT: i32 = 272;
const HOME_CARD_WIDTH: i32 = 216;
const HOME_CARD_HEIGHT: i32 = 122;
const HOME_MOVIE_WIDTH: i32 = 150;
const HOME_MOVIE_HEIGHT: i32 = 225;
const STUDIO_SIDEBAR_BREAKPOINT: i32 = 1040;

fn humanize_location(path: &str, raw: &str) -> String {
    let lower_path = path.to_lowercase();
    let lower_raw = raw.to_lowercase();
    if lower_path.starts_with("okpjellyfin://")
        || lower_raw.contains("jellyfin")
        || (lower_path.contains("/videos/") && lower_path.contains("mediasourceid="))
    {
        return "Jellyfin".to_owned();
    }
    if lower_path.contains("youtube.com")
        || lower_path.contains("youtu.be")
        || lower_raw == "youtube"
    {
        return "YouTube".to_owned();
    }
    if lower_path.starts_with("/tmp/")
        || lower_path.starts_with("/var/tmp/")
        || lower_raw == "var › tmp"
        || lower_raw == "tmp"
    {
        return "Temp".to_owned();
    }
    let normalized = raw.trim();
    for folder in [
        "Downloads",
        "Videos",
        "Music",
        "Movies",
        "Pictures",
        "Documents",
        "Desktop",
    ] {
        if normalized.eq_ignore_ascii_case(folder)
            || normalized.ends_with(&format!("› {folder}"))
            || lower_path.contains(&format!("/{}/", folder.to_lowercase()))
        {
            return folder.to_owned();
        }
    }
    if let Some((_, tail)) = normalized.rsplit_once('›') {
        let leaf = tail.trim();
        if !leaf.is_empty()
            && !leaf.eq_ignore_ascii_case("var")
            && !leaf.eq_ignore_ascii_case("home")
        {
            return leaf.to_owned();
        }
    }
    if normalized.is_empty() {
        "Local".to_owned()
    } else {
        normalized.to_owned()
    }
}

fn clean_state_label(item: &HistoryItem) -> String {
    match item.state_kind {
        HistoryStateKind::Finished => "✓ Finished".to_owned(),
        HistoryStateKind::Barely => String::new(),
        HistoryStateKind::Progress => {
            let trimmed = item.state_label.trim();
            if trimmed.eq_ignore_ascii_case("duration unknown") || trimmed == "0%" {
                String::new()
            } else {
                trimmed.to_owned()
            }
        }
    }
}

fn compute_grid_columns(avail_width: i32, card_width: i32, gap: i32, max_cols: i32) -> i32 {
    if avail_width <= card_width {
        return 1;
    }
    ((avail_width + gap) / (card_width + gap)).clamp(1, max_cols)
}

const WELCOME_WRAPPER_WIDTH: i32 = 744;
const WELCOME_HORIZONTAL_PADDING: i32 = 32;
pub(crate) const RECENT_CARD_WIDTH: i32 = 194;
#[allow(dead_code)]
const RECENT_CARD_HEIGHT: i32 = 110;
const RECENT_SHELF_ROW_HEIGHT: i32 = 148;
const RECENT_GAP: i32 = 14;
const HISTORY_COLUMN_WIDTH: i32 = 48;
const HISTORY_BUTTON_SIZE: i32 = 36;
const HISTORY_BUTTON_INSET: i32 = (HISTORY_COLUMN_WIDTH - HISTORY_BUTTON_SIZE) / 2;
const WELCOME_CONTENT_WIDTH: i32 = WELCOME_WRAPPER_WIDTH - 2 * WELCOME_HORIZONTAL_PADDING;
const WELCOME_SHELF_TRAILING_SPACE: i32 = WELCOME_WRAPPER_WIDTH
    - 2 * WELCOME_HORIZONTAL_PADDING
    - 3 * RECENT_CARD_WIDTH
    - HISTORY_COLUMN_WIDTH
    - 3 * RECENT_GAP;
const WELCOME_ACTION_COLUMN_WIDTH: i32 = 132;
const WELCOME_ACTION_GAP: i32 = 14;
#[cfg(test)]
const WELCOME_DROP_TARGET_WIDTH: i32 =
    WELCOME_CONTENT_WIDTH - WELCOME_ACTION_COLUMN_WIDTH - WELCOME_ACTION_GAP;
const WELCOME_ACTION_ROW_HEIGHT: i32 = 84;
const WELCOME_ACTION_BUTTON_GAP: i32 = 8;
const HISTORY_WRAPPER_WIDTH: i32 = 1440;
const HISTORY_ROW_MIN_HEIGHT: i32 = 60;
const HISTORY_METADATA_WIDTH: i32 = 104;

fn history_page_width(viewport_width: i32) -> i32 {
    viewport_width.clamp(0, HISTORY_WRAPPER_WIDTH)
}

fn welcome_action_row_stacks(width: i32) -> bool {
    width < WELCOME_CONTENT_WIDTH
}

/// Let a run of idle-canvas prose reflow instead of setting a floor under the window.
///
/// A GtkLabel that neither wraps nor ellipsizes reports its whole text as its *minimum*
/// width, and a minimum propagates all the way up: the idle canvas ends up unable to be
/// narrower than its longest sentence, and a window narrower than that - a portrait fit, a
/// tiling compositor, a hand drag - gets the canvas' minimum allocated inside it and clips
/// the overflow rather than compressing it (#716). Wrapping keeps the whole sentence
/// readable, which ellipsizing a headline would not, and leaves the natural width alone so
/// the canonical desktop layout is unchanged.
pub(crate) fn reflowing_copy(label: &gtk::Label) {
    label.set_wrap(true);
    // Word boundaries first, but a single unbreakable token - a long file name, a URL - may
    // still be broken rather than allowed back out past the window edge.
    label.set_wrap_mode(pango::WrapMode::WordChar);
    // The natural width stays the un-wrapped sentence, so every width at or above the
    // canonical desktop layout renders exactly as it did before; only the minimum moves.
    label.set_natural_wrap_mode(gtk::NaturalWrapMode::None);
}

/// What Welcome and History show besides the history itself: the private session, the
/// retention setting, the posters generated so far, and the minute (dates, and media deleted
/// outside the player, are read when the pages are built).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IdleInputs {
    private_session: bool,
    retention: okp_core::settings::HistoryRetention,
    posters: u64,
    pub(super) minute: u64,
}

impl IdleInputs {
    pub(super) fn now(state: &PlayerState) -> Self {
        Self {
            private_session: state.private_session,
            retention: state.settings.history_retention(),
            posters: crate::thumbnails::posters_finished(),
            minute: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_secs() / 60),
        }
    }
}

impl EmptySurface {
    /// The session history changed what Welcome and History list (its `changed` event), or
    /// they were hidden: rebuild them the next time they own the window.
    pub(crate) fn mark_stale(&self) {
        self.stale.set(true);
    }

    /// Rebuild Welcome and History only when what they show changed: a history event
    /// ([`EmptySurface::mark_stale`]), a poster finished, the private session or retention
    /// setting, and the minute. They no longer re-read the history on every engine poll.
    pub(crate) fn refresh_when_stale(
        &self,
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        status_toast: Rc<StatusToast>,
    ) {
        let inputs = IdleInputs::now(&state.borrow());
        self.refresh_for_inputs(parent, state, status_toast, inputs);
    }

    pub(super) fn refresh_for_inputs(
        &self,
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        status_toast: Rc<StatusToast>,
        inputs: IdleInputs,
    ) {
        let stale = self.stale.replace(false);
        if !stale && self.inputs.get() == Some(inputs) {
            return;
        }
        self.inputs.set(Some(inputs));
        self.refresh(parent, state, status_toast);
    }

    pub(crate) fn refresh(
        &self,
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        status_toast: Rc<StatusToast>,
    ) {
        let mut welcome_model = {
            let state = state.borrow();
            state.history.welcome_shelf(WELCOME_ITEM_LIMIT)
        };
        if env::var("OKP_WELCOME_STATE").ok().as_deref() == Some("empty") {
            welcome_model = WelcomeShelf::Empty;
        }
        // Existing recents remain fully readable in a private session. Cached posters stay
        // visible, while missing poster generation is paused so the session creates no trace.
        if let WelcomeShelf::Items(items) = &mut welcome_model {
            crate::thumbnails::project_posters(items, state.borrow().private_session);
        }
        if self.model.borrow().as_ref() != Some(&welcome_model) {
            *self.model.borrow_mut() = Some(welcome_model.clone());
            let (page, history_button) = welcome_page(
                self.clone(),
                parent,
                Rc::clone(state),
                Rc::clone(&status_toast),
                &welcome_model,
            );
            *self.welcome_history_button.borrow_mut() = history_button;
            replace_box_child(&self.welcome_host, &page);
            self.render_home_movies();
        }
        self.sync_shell_chrome();
        self.sync_footer(state.borrow().private_session);

        if self.page.get() == IdlePage::History
            && env::var("OKP_HISTORY_STATE").ok().as_deref() != Some("loading")
        {
            let history_model = history_surface_model(state);
            if self.history_model.borrow().as_ref() != Some(&history_model) {
                *self.history_model.borrow_mut() = Some(history_model.clone());
                replace_box_child(
                    &self.history_host,
                    &history_page(
                        self.clone(),
                        parent,
                        Rc::clone(state),
                        Rc::clone(&status_toast),
                        history_model,
                    ),
                );
                self.sync_footer(state.borrow().private_session);
            }
        }
    }

    pub(crate) fn show_history(
        &self,
        parent: &gtk::ApplicationWindow,
        state: Rc<RefCell<PlayerState>>,
        status_toast: Rc<StatusToast>,
    ) {
        if self.page.replace(IdlePage::History) == IdlePage::History {
            return;
        }
        self.footer_left_icon
            .set_icon_name(Some("okp-go-previous-symbolic"));
        self.footer_left_label.set_text("Home");
        self.leave_music_pages();
        self.sync_shell_chrome();
        self.sync_footer(state.borrow().private_session);
        replace_box_child(&self.history_host, &history_loading_page());
        self.stack.set_visible_child_name("history");
        if env::var("OKP_HISTORY_STATE").ok().as_deref() == Some("loading") {
            return;
        }

        let surface = self.clone();
        let parent = parent.clone();
        glib::timeout_add_local_once(Duration::from_millis(HISTORY_LOADING_MILLIS), move || {
            if surface.page.get() != IdlePage::History {
                return;
            }
            let model = history_surface_model(&state);
            *surface.history_model.borrow_mut() = Some(model.clone());
            replace_box_child(
                &surface.history_host,
                &history_page(surface.clone(), &parent, state, status_toast, model),
            );
        });
    }

    pub(crate) fn show_welcome(&self) {
        if self.page.replace(IdlePage::Welcome) == IdlePage::Welcome {
            return;
        }
        self.stack.set_visible_child_name("welcome");
        self.leave_music_pages();
        self.footer_left_icon
            .set_icon_name(Some("okp-document-open-recent-symbolic"));
        self.footer_left_label.set_text("History");
        self.sync_shell_chrome();
    }

    /// Music: the album grid and the selected album, with the Music bar.
    pub(crate) fn show_music(&self) {
        self.page.set(IdlePage::Music);
        self.enter_music_page("music", &self.nav_music_button);
        self.music.set_showing_now(false);
    }

    /// Now Playing: the playing track's artwork, with the same Music bar.
    pub(crate) fn show_now_playing(&self) {
        self.page.set(IdlePage::NowPlaying);
        self.enter_music_page("now", &self.nav_music_button);
        self.music.set_showing_now(true);
    }

    pub(crate) fn set_music_queue_open(&self, open: bool) {
        self.music.set_queue_open(open);
    }

    fn enter_music_page(&self, child: &str, selected: &gtk::Button) {
        self.stack.set_visible_child_name(child);
        selected.add_css_class("is-selected");
        self.sync_shell_chrome();
    }

    /// Library: Jellyfin sign-in, the libraries sidebar and the folder grid.
    pub(crate) fn show_library(&self) {
        self.page.set(IdlePage::Library);
        self.stack.set_visible_child_name("library");
        self.leave_music_pages();
        self.nav_library_button.add_css_class("is-selected");
        self.sidebar_library_button.add_css_class("is-selected");
        self.sync_shell_chrome();
        self.library.shown();
    }

    fn leave_music_pages(&self) {
        self.nav_library_button.remove_css_class("is-selected");
        self.sidebar_library_button.remove_css_class("is-selected");
        self.nav_music_button.remove_css_class("is-selected");
        self.music_bar.set_visible(false);
        self.music.set_showing_now(false);
    }

    pub(crate) fn sync_shell_chrome(&self) {
        let page = self.page.get();
        let width = self
            .canvas
            .root()
            .and_downcast::<gtk::Window>()
            .map(|window| {
                if window.width() > 0 {
                    window.width()
                } else {
                    window.default_width()
                }
            })
            .unwrap_or(1280);
        let wide = width >= STUDIO_SIDEBAR_BREAKPOINT;
        let is_empty = matches!(self.model.borrow().as_ref(), Some(WelcomeShelf::Empty));
        let show_sidebar = !self.is_preview_substrate.get()
            && page != IdlePage::Library
            && wide
            && self.sidebar_open.get();

        self.sidebar_revealer.set_visible(show_sidebar);
        self.sidebar_revealer.set_reveal_child(show_sidebar);
        self.top_left_nav.set_visible(!show_sidebar);
        self.sidebar_toggle_button
            .set_visible(wide && page != IdlePage::Library);
        self.top_back_button
            .set_visible(page != IdlePage::Welcome && width < 820);
        self.top_settings_button.set_visible(!show_sidebar);
        self.top_search_button
            .set_visible(matches!(page, IdlePage::Welcome));

        for (btn, active) in [
            (&self.nav_home_button, page == IdlePage::Welcome),
            (&self.nav_history_button, page == IdlePage::History),
            (
                &self.nav_music_button,
                matches!(page, IdlePage::Music | IdlePage::NowPlaying),
            ),
            (&self.nav_library_button, page == IdlePage::Library),
            (&self.sidebar_home_button, page == IdlePage::Welcome),
            (&self.sidebar_history_button, page == IdlePage::History),
            (
                &self.sidebar_music_button,
                matches!(page, IdlePage::Music | IdlePage::NowPlaying),
            ),
            (&self.sidebar_library_button, page == IdlePage::Library),
            (&self.sidebar_movies_button, false),
            (&self.nav_movies_button, false),
        ] {
            if active {
                btn.add_css_class("is-selected");
            } else {
                btn.remove_css_class("is-selected");
            }
        }

        // Keep the redundant bottom footer hidden now that the Studio sidebar and top
        // chrome own Open File/URL, History and Settings navigation.
        self.footer.set_visible(false);
        let on_home = page == IdlePage::Welcome;
        self.footer_open_file.set_visible(on_home && width >= 560);
        self.footer_open_url.set_visible(on_home && width >= 560);
        self.footer_left.set_visible(page == IdlePage::History);
        self.footer_drop_hint.set_visible(on_home && width >= 720);
        self.footer_hint_sep.set_visible(on_home && width >= 720);

        let connected = self.library.connected_summary().is_some();
        self.sidebar_jellyfin_dot.set_visible(connected);
        self.sidebar_movies_button
            .set_visible(connected || crate::jellyfin_view::LibrarySurface::has_saved_session());
        self.nav_movies_button
            .set_visible(connected || crate::jellyfin_view::LibrarySurface::has_saved_session());

        let show_center_pills = !show_sidebar && width >= 820;
        self.nav_center_pills.set_visible(show_center_pills);
        // With the destinations already in the strip, the menu beside it only opens things.
        self.nav_browse_label
            .set_text(if show_center_pills { "Open" } else { "Browse" });
        for destination in &self.nav_menu_destinations {
            destination.set_visible(!show_center_pills);
        }
        if page == IdlePage::Welcome && !is_empty {
            self.canvas.add_css_class("is-home-hero");
        } else {
            self.canvas.remove_css_class("is-home-hero");
        }
        self.sync_narrow_nav();
    }

    pub(crate) fn scroll_welcome_to(&self, y: f64) {
        if let Some(scroller) = self
            .welcome_host
            .first_child()
            .and_downcast::<gtk::ScrolledWindow>()
        {
            let adj = scroller.vadjustment();
            adj.set_value(y.clamp(adj.lower(), (adj.upper() - adj.page_size()).max(0.0)));
        }
    }

    pub(crate) fn set_home_movies(
        &self,
        movies: Vec<crate::jellyfin_view::HomeMovieItem>,
        textures: std::collections::HashMap<String, gdk::Texture>,
    ) {
        *self.home_movies.borrow_mut() = (movies, textures);
        self.render_home_movies();
        self.sync_shell_chrome();
    }

    fn render_home_movies(&self) {
        let Some(host) = self.home_movies_host.borrow().clone() else {
            return;
        };
        while let Some(child) = host.first_child() {
            host.remove(&child);
        }
        let (movies, textures) = self.home_movies.borrow().clone();
        if movies.is_empty() {
            host.set_visible(false);
            return;
        }
        host.set_visible(true);
        let heading = gtk::Button::with_label("Movies ›");
        heading.add_css_class("okp-home-history-heading");
        heading.set_has_frame(false);
        heading.set_halign(gtk::Align::Start);
        {
            let surf = self.clone();
            heading.connect_clicked(move |_| {
                surf.library.open_collection("movies");
                surf.show_library();
            });
        }
        host.append(&heading);

        let rail = gtk::ScrolledWindow::new();
        rail.add_css_class("okp-home-movies-scroller");
        rail.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        rail.set_hexpand(true);
        rail.set_min_content_height(HOME_MOVIE_HEIGHT + 64);

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        row.add_css_class("okp-home-movies-rail");
        row.set_margin_top(4);
        row.set_margin_bottom(8);
        for movie in &movies {
            row.append(&home_movie_poster_card(
                movie,
                textures.get(&movie.id),
                self.clone(),
            ));
        }
        rail.set_child(Some(&row));
        host.append(&rail);
    }

    /// Narrow windows keep the pills that fit beside the return pill and window buttons.
    pub(crate) fn sync_narrow_nav(&self) {
        let parent_width = self
            .canvas
            .root()
            .and_downcast::<gtk::Window>()
            .map(|window| {
                if window.width() > 0 {
                    window.width()
                } else {
                    window.default_width()
                }
            })
            .unwrap_or(1280);
        let narrow = parent_width < 560;
        let music_page = matches!(self.page.get(), IdlePage::Music | IdlePage::NowPlaying);
        let music = music_page || self.music_present.get();
        self.nav_title.set_visible(!narrow);
        self.nav_music_button.set_visible(!narrow || music);
        // The pill names what it returns to; a bare play glyph beside the strip read as a
        // second, unexplained Play button.
        self.nav_return_label.set_visible(true);
        self.nav_return_label.set_max_width_chars(
            if narrow || (820..1100).contains(&parent_width) {
                12
            } else {
                22
            },
        );
    }

    /// The poll's view of the lanes: whether Music owns the window, and what the return pill
    /// brings back (a parked film, by title and position).
    pub(crate) fn sync_music_lanes(
        &self,
        music_owns: bool,
        music_parked: bool,
        parked_video: Option<(String, f64)>,
    ) {
        self.music_present.set(music_owns || music_parked);
        let was = self.music_owns.replace(music_owns);
        if music_owns && !was {
            self.browsing_overlay.set(true);
            if !matches!(self.page.get(), IdlePage::Music | IdlePage::NowPlaying) {
                self.show_music();
            }
        }
        let swaps = music_owns && parked_video.is_some();
        self.return_swaps_lanes.set(swaps);
        if let Some((title, position)) = parked_video.filter(|_| music_owns) {
            let narrow = self
                .canvas
                .root()
                .and_downcast::<gtk::Window>()
                .is_some_and(|window| {
                    let w = if window.width() > 0 {
                        window.width()
                    } else {
                        window.default_width()
                    };
                    w < 560
                });
            let text = if narrow {
                title
            } else {
                format!(
                    "{title}  {}",
                    okp_core::music_library::format_clock(position)
                )
            };
            self.nav_return_label.set_text(&text);
            self.nav_return_button
                .set_tooltip_text(Some("Return to the video where it stopped"));
        } else {
            self.nav_return_button
                .set_tooltip_text(Some("Return to active video"));
        }
        self.music.update();
        self.sync_shell_chrome();
    }

    fn sync_footer(&self, private_session: bool) {
        self.footer_status.set_text(if private_session {
            "Private session"
        } else {
            "Recording history"
        });
        if private_session {
            self.footer_status.add_css_class("is-private");
            self.top_private_button.add_css_class("is-active");
        } else {
            self.footer_status.remove_css_class("is-private");
            self.top_private_button.remove_css_class("is-active");
        }
        if self.top_private_button.is_active() != private_session {
            self.top_private_button.set_active(private_session);
        }
    }
}

fn welcome_page(
    surface: EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    model: &WelcomeShelf,
) -> (gtk::ScrolledWindow, Option<gtk::Button>) {
    let scroller = gtk::ScrolledWindow::new();
    scroller.add_css_class("okp-idle-scroller");
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_hexpand(true);
    scroller.set_vexpand(true);

    match model {
        WelcomeShelf::Empty => {
            let center = gtk::CenterBox::new();
            center.set_hexpand(true);
            center.set_vexpand(true);
            let page = first_run_welcome(
                surface.clone(),
                parent,
                Rc::clone(&state),
                Rc::clone(&status_toast),
            );
            center.set_center_widget(Some(&page));
            scroller.set_child(Some(&center));
            (scroller, None)
        }
        WelcomeShelf::Items(items) => {
            let (page, button) = continue_watching_welcome(
                surface.clone(),
                parent,
                Rc::clone(&state),
                Rc::clone(&status_toast),
                items,
            );
            scroller.set_child(Some(&page));
            (scroller, Some(button))
        }
    }
}

fn first_run_welcome(
    surface: EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.add_css_class("okp-welcome-first-run");
    content.add_css_class("okp-start-page");
    content.set_halign(gtk::Align::Center);
    content.set_valign(gtk::Align::Center);
    content.set_size_request(-1, -1);

    let intro = gtk::Box::new(gtk::Orientation::Horizontal, 22);
    intro.add_css_class("okp-start-intro");
    intro.append(&launcher_brand_tile(48, "okp-welcome-brand-tile"));
    let words = gtk::Box::new(gtk::Orientation::Vertical, 6);
    words.set_valign(gtk::Align::Center);
    let title = gtk::Label::new(Some("What would you like to play?"));
    title.add_css_class("okp-first-run-title");
    title.add_css_class("okp-start-title");
    title.set_xalign(0.0);
    reflowing_copy(&title);
    words.append(&title);
    let copy = gtk::Label::new(Some(
        "Open a video, a song or a whole folder, paste a link, or browse your libraries. \
         You can also drop files anywhere in this window.",
    ));
    copy.add_css_class("okp-first-run-copy");
    copy.add_css_class("okp-start-copy");
    copy.set_xalign(0.0);
    reflowing_copy(&copy);
    words.append(&copy);
    intro.append(&words);
    content.append(&intro);

    content.append(&start_action_tiles(
        surface,
        parent,
        state,
        status_toast,
        false,
    ));
    content
}

/// The four ways into the player, as large tiles on an empty Home and empty History, and as
/// a compact row under the Home hero: a file, a link, the music library and Jellyfin.
pub(crate) fn start_action_tiles(
    surface: EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    compact: bool,
) -> gtk::FlowBox {
    let tiles = gtk::FlowBox::new();
    tiles.add_css_class("okp-start-tiles");
    if compact {
        tiles.add_css_class("is-compact");
    }
    tiles.set_selection_mode(gtk::SelectionMode::None);
    tiles.set_homogeneous(true);
    tiles.set_min_children_per_line(2);
    tiles.set_max_children_per_line(4);
    tiles.set_column_spacing(if compact { 10 } else { 14 });
    tiles.set_row_spacing(if compact { 10 } else { 14 });
    tiles.set_activate_on_single_click(true);
    tiles.set_valign(gtk::Align::Start);

    let has_jellyfin = crate::jellyfin_view::LibrarySurface::has_saved_session();
    let entries: [(&str, &str, &str, &str); 4] = [
        (
            "okp-document-open-symbolic",
            "Open a file",
            "Video, music or a folder",
            "file",
        ),
        (
            "okp-insert-link-symbolic",
            "Open a link",
            "YouTube or any stream URL",
            "link",
        ),
        (
            "okp-audio-x-generic-symbolic",
            "Music",
            "Albums on this device and Jellyfin",
            "music",
        ),
        (
            "okp-network-server-symbolic",
            "Jellyfin",
            if has_jellyfin {
                "Movies, shows and music"
            } else {
                "Connect your media server"
            },
            "library",
        ),
    ];
    for (icon_name, title, detail, action) in entries {
        let button = gtk::Button::new();
        button.add_css_class("okp-start-tile");
        button.add_css_class(&format!("is-{action}"));
        button.set_has_frame(false);
        button.set_tooltip_text(Some(detail));
        let body = gtk::Box::new(
            if compact {
                gtk::Orientation::Horizontal
            } else {
                gtk::Orientation::Vertical
            },
            if compact { 12 } else { 14 },
        );
        body.set_valign(gtk::Align::Center);
        let badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        badge.add_css_class("okp-start-tile-icon");
        badge.set_halign(gtk::Align::Start);
        badge.set_valign(gtk::Align::Center);
        let edge = if compact { 36 } else { 44 };
        badge.set_size_request(edge, edge);
        // The glyph expands inside the badge; the badge itself must not take the tile's
        // spare room, or the text drifts away from its icon.
        badge.set_hexpand(false);
        badge.set_vexpand(false);
        let icon = gtk::Image::from_icon_name(icon_name);
        icon.set_pixel_size(if compact { 17 } else { 20 });
        icon.set_hexpand(true);
        icon.set_vexpand(true);
        icon.set_halign(gtk::Align::Center);
        icon.set_valign(gtk::Align::Center);
        badge.append(&icon);
        body.append(&badge);
        let words = gtk::Box::new(gtk::Orientation::Vertical, 3);
        words.set_valign(gtk::Align::Center);
        let heading = gtk::Label::new(Some(title));
        heading.add_css_class("okp-start-tile-title");
        heading.set_xalign(0.0);
        words.append(&heading);
        let sub = gtk::Label::new(Some(detail));
        sub.add_css_class("okp-start-tile-detail");
        sub.set_xalign(0.0);
        sub.set_wrap(true);
        sub.set_wrap_mode(pango::WrapMode::WordChar);
        if compact {
            sub.set_ellipsize(pango::EllipsizeMode::End);
            sub.set_wrap(false);
        }
        words.append(&sub);
        body.append(&words);
        button.set_child(Some(&body));
        let parent = parent.clone();
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        let surface = surface.clone();
        button.connect_clicked(move |_| match action {
            "file" => open_media_dialog(&parent, Rc::clone(&state), Rc::clone(&status_toast)),
            "link" => open_url_dialog(&parent, Rc::clone(&state), Rc::clone(&status_toast)),
            "music" => surface.show_music(),
            _ => surface.show_library(),
        });
        tiles.append(&button);
    }
    // Four tiles in a row or two rows of two: never three and an orphan. The choice follows
    // the scrolled page around the tiles, whose width does not depend on the tiles.
    let min_tile = if compact { 200 } else { 220 };
    let spacing = tiles.column_spacing();
    let fit = move |tiles: &gtk::FlowBox, page_width: i32| {
        let columns =
            okp_core::shell_layout::start_tile_columns(page_width - 112, min_tile, spacing);
        if tiles.max_children_per_line() != columns {
            tiles.set_min_children_per_line(columns);
            tiles.set_max_children_per_line(columns);
        }
        if !compact {
            // A wide page gives the tiles its width, up to a readable size.
            let width =
                okp_core::shell_layout::start_tile_width(page_width - 112, columns, spacing);
            let mut child = tiles.first_child();
            while let Some(slot) = child {
                child = slot.next_sibling();
                if let Some(tile) = slot.first_child()
                    && tile.width_request() != width
                {
                    tile.set_width_request(width);
                }
            }
        }
    };
    tiles.connect_map(move |tiles| {
        let Some(page) = tiles
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
        else {
            return;
        };
        fit(tiles, page.width());
        let weak = tiles.downgrade();
        page.hadjustment()
            .connect_page_size_notify(move |adjustment| {
                if let Some(tiles) = weak.upgrade() {
                    fit(&tiles, adjustment.page_size() as i32);
                }
            });
    });
    // A FlowBox child is focusable on its own; leave focus and activation to the buttons.
    let mut child = tiles.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        widget.set_focusable(false);
    }
    tiles
}

fn continue_watching_welcome(
    surface: EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    items: &[HistoryItem],
) -> (gtk::Box, gtk::Button) {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.add_css_class("okp-welcome-recents");
    content.add_css_class("okp-home-full-bleed");
    content.set_hexpand(true);
    content.set_halign(gtk::Align::Fill);
    content.set_valign(gtk::Align::Start);

    let total_count = items.len();
    let show_all_button = gtk::Button::with_label(&format!("Show all ({total_count}) ›"));
    show_all_button.add_css_class("okp-home-show-all-pill");
    show_all_button.set_has_frame(false);
    show_all_button.set_halign(gtk::Align::End);
    show_all_button.set_valign(gtk::Align::Start);
    {
        let sa_surface = surface.clone();
        let sa_parent = parent.clone();
        let sa_state = Rc::clone(&state);
        let sa_toast = Rc::clone(&status_toast);
        show_all_button.connect_clicked(move |_| {
            sa_surface.show_history(&sa_parent, Rc::clone(&sa_state), Rc::clone(&sa_toast));
        });
    }

    if let Some(hero_item) = items.first() {
        let win_w = if parent.width() > 0 {
            parent.width()
        } else {
            parent.default_width()
        };
        let win_h = if parent.height() > 0 {
            parent.height()
        } else {
            parent.default_height()
        };
        let hero_h = if win_h > 0 {
            ((win_h as f64 * 0.40).round() as i32).clamp(276, 408)
        } else {
            HOME_HERO_HEIGHT
        };
        let narrow_hero = win_w > 0 && win_w < 1150;
        show_all_button.set_visible(false);
        content.append(&home_hero_card(
            hero_item,
            hero_h,
            narrow_hero,
            &show_all_button,
            surface.clone(),
            Rc::clone(&state),
            Rc::clone(&status_toast),
        ));
    }

    let quick = gtk::Box::new(gtk::Orientation::Vertical, 0);
    quick.add_css_class("okp-home-quick-section");
    quick.set_hexpand(true);
    quick.append(&start_action_tiles(
        surface.clone(),
        parent,
        Rc::clone(&state),
        Rc::clone(&status_toast),
        true,
    ));
    content.append(&quick);

    let history_section = gtk::Box::new(gtk::Orientation::Vertical, 12);
    history_section.add_css_class("okp-home-history-section");
    history_section.set_hexpand(true);
    history_section.set_halign(gtk::Align::Fill);

    let history_heading = gtk::Button::with_label("History ›");
    history_heading.add_css_class("okp-home-history-heading");
    history_heading.set_has_frame(false);
    history_heading.set_halign(gtk::Align::Start);
    {
        let hh_surface = surface.clone();
        let hh_parent = parent.clone();
        let hh_state = Rc::clone(&state);
        let hh_toast = Rc::clone(&status_toast);
        history_heading.connect_clicked(move |_| {
            hh_surface.show_history(&hh_parent, Rc::clone(&hh_state), Rc::clone(&hh_toast));
        });
    }
    history_section.append(&history_heading);

    let shelf_scroller = gtk::ScrolledWindow::new();
    shelf_scroller.add_css_class("okp-home-movies-scroller");
    shelf_scroller.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
    shelf_scroller.set_hexpand(true);
    let shelf = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    shelf.add_css_class("okp-recents-shelf");
    shelf.add_css_class("okp-home-history-shelf");
    shelf.set_halign(gtk::Align::Start);
    shelf.set_margin_top(2);
    shelf.set_margin_bottom(6);
    // The hero already shows the first item: the shelf starts after it, and a history of
    // one leaves no shelf at all rather than the same title twice.
    let shelf_range = okp_core::shell_layout::home_history_shelf(items.len(), 6);
    history_section.set_visible(!shelf_range.is_empty());
    for item in &items[shelf_range] {
        let card = home_continuation_card(
            item,
            surface.clone(),
            Rc::clone(&state),
            Rc::clone(&status_toast),
        );
        shelf.append(&card);
    }
    shelf_scroller.set_child(Some(&shelf));
    history_section.append(&shelf_scroller);
    content.append(&history_section);

    let movies_section = gtk::Box::new(gtk::Orientation::Vertical, 12);
    movies_section.add_css_class("okp-home-movies-section");
    movies_section.set_hexpand(true);
    movies_section.set_halign(gtk::Align::Fill);
    movies_section.set_visible(false);
    *surface.home_movies_host.borrow_mut() = Some(movies_section.clone());
    content.append(&movies_section);

    let _ = (
        WELCOME_ACTION_COLUMN_WIDTH,
        WELCOME_ACTION_ROW_HEIGHT,
        WELCOME_ACTION_BUTTON_GAP,
    );
    (content, show_all_button)
}

pub(crate) fn home_hero_action_label(state_kind: HistoryStateKind) -> &'static str {
    match state_kind {
        HistoryStateKind::Progress => "Resume",
        HistoryStateKind::Finished | HistoryStateKind::Barely => "Play",
    }
}

fn home_hero_fallback_art(is_audio: bool, is_dark: bool) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.add_css_class("okp-home-hero-art");
    area.set_hexpand(true);
    area.set_vexpand(true);
    area.set_can_target(false);
    area.set_draw_func(move |_area, cr, width, height| {
        let w = f64::from(width);
        let h = f64::from(height);
        if w <= 1.0 || h <= 1.0 {
            return;
        }
        let bg = cairo::LinearGradient::new(0.0, 0.0, w, h);
        let c_canvas = palette::active_surface_color("canvas").unit();
        let c_surface = palette::active_surface_color("surfaceRaised").unit();
        let c_selected = palette::active_surface_color("selected").unit();
        let c_accent = palette::active_surface_color("accent").unit();
        bg.add_color_stop_rgb(0.0, c_canvas.0, c_canvas.1, c_canvas.2);
        bg.add_color_stop_rgb(0.55, c_surface.0, c_surface.1, c_surface.2);
        bg.add_color_stop_rgb(1.0, c_selected.0, c_selected.1, c_selected.2);
        let _ = cr.set_source(&bg);
        let _ = cr.paint();

        let cx = w * 0.74;
        let cy = h * 0.44;
        let radius = f64::max(w, h) * 0.36;
        let halo = cairo::RadialGradient::new(cx, cy, radius * 0.05, cx, cy, radius);
        halo.add_color_stop_rgba(
            0.0,
            c_accent.0,
            c_accent.1,
            c_accent.2,
            if is_dark { 0.24 } else { 0.20 },
        );
        halo.add_color_stop_rgba(
            0.55,
            c_selected.0,
            c_selected.1,
            c_selected.2,
            if is_dark { 0.12 } else { 0.26 },
        );
        halo.add_color_stop_rgba(1.0, c_canvas.0, c_canvas.1, c_canvas.2, 0.0);
        let _ = cr.set_source(&halo);
        let _ = cr.paint();

        let _ = cr.save();
        let art_scale = f64::min(h / 180.0, 1.85);
        let origin_x = w * 0.73;
        let origin_y = h * 0.50;
        cr.translate(origin_x, origin_y);
        cr.scale(art_scale, art_scale);
        let (r, g, b) = c_accent;

        if is_audio {
            // Balanced studio spectrum motif on the right half for audio tracks without cover art.
            let bars: [(f64, f64, f64); 11] = [
                (-110.0, 22.0, 0.10),
                (-92.0, 42.0, 0.14),
                (-74.0, 68.0, 0.18),
                (-56.0, 50.0, 0.22),
                (-38.0, 86.0, 0.26),
                (-20.0, 64.0, 0.24),
                (-2.0, 96.0, 0.28),
                (16.0, 58.0, 0.22),
                (34.0, 74.0, 0.18),
                (52.0, 44.0, 0.14),
                (70.0, 26.0, 0.10),
            ];
            cr.set_line_cap(cairo::LineCap::Round);
            cr.set_line_width(7.5);
            for (bx, bh, alpha) in bars {
                cr.set_source_rgba(r, g, b, alpha);
                cr.move_to(bx, -bh / 2.0);
                cr.line_to(bx, bh / 2.0);
                let _ = cr.stroke();
            }
        } else {
            let ticks: [(f64, f64, f64, f64, f64); 5] = [
                (-82.0, -7.0, 7.0, 14.0, 0.10),
                (-68.0, -13.0, 7.0, 26.0, 0.15),
                (-54.0, -21.0, 7.0, 42.0, 0.22),
                (-40.0, -30.0, 7.0, 60.0, 0.28),
                (-26.0, -40.0, 7.0, 80.0, 0.36),
            ];
            cr.set_line_cap(cairo::LineCap::Round);
            for (tx, ty, tw, th, alpha) in ticks {
                cr.set_source_rgba(r, g, b, alpha);
                cr.set_line_width(tw);
                cr.move_to(tx, ty + tw / 2.0);
                cr.line_to(tx, ty + th - tw / 2.0);
                let _ = cr.stroke();
            }
            cr.set_line_join(cairo::LineJoin::Round);
            cr.move_to(-4.0, -38.0);
            cr.line_to(62.0, 0.0);
            cr.line_to(-4.0, 38.0);
            cr.close_path();
            cr.set_source_rgba(r, g, b, 0.22);
            cr.set_line_width(9.0);
            let _ = cr.fill_preserve();
            let _ = cr.stroke();
        }
        let _ = cr.restore();
    });
    area
}

fn home_hero_card(
    item: &HistoryItem,
    hero_h: i32,
    narrow_hero: bool,
    show_all_button: &gtk::Button,
    surface: EmptySurface,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Overlay {
    let hero = gtk::Overlay::new();
    hero.add_css_class("okp-home-hero");
    if narrow_hero {
        hero.add_css_class("is-narrow-hero");
    }
    hero.set_hexpand(true);
    hero.set_halign(gtk::Align::Fill);
    hero.set_size_request(-1, hero_h);
    hero.set_overflow(gtk::Overflow::Hidden);

    let is_audio = okp_core::poster_frame::classify_source(&item.path)
        == okp_core::poster_frame::PosterSource::Audio;
    let backdrop = gtk::Box::new(gtk::Orientation::Vertical, 0);
    backdrop.add_css_class("okp-home-hero-backdrop");
    backdrop.set_hexpand(true);
    backdrop.set_vexpand(true);
    backdrop.set_size_request(-1, hero_h);
    hero.set_child(Some(&backdrop));
    if let Some(path) = item
        .poster_path
        .as_deref()
        .map(Path::new)
        .filter(|path| path.is_file())
    {
        let picture = gtk::Picture::for_filename(path);
        picture.add_css_class("okp-home-hero-picture");
        picture.set_can_target(false);
        picture.set_hexpand(true);
        picture.set_vexpand(true);
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Cover);
        // A late poster must fill the existing hero without moving History down.
        hero.add_overlay(&picture);
        hero.set_measure_overlay(&picture, false);
    } else {
        backdrop.append(&home_hero_fallback_art(is_audio, surface.is_dark.get()));
    }
    let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
    scrim.add_css_class("okp-home-hero-scrim");
    scrim.set_hexpand(true);
    scrim.set_vexpand(true);
    scrim.set_can_target(false);
    hero.add_overlay(&scrim);

    let bottom_fade = gtk::Box::new(gtk::Orientation::Vertical, 0);
    bottom_fade.add_css_class("okp-home-hero-bottom-fade");
    bottom_fade.set_hexpand(true);
    bottom_fade.set_vexpand(true);
    bottom_fade.set_can_target(false);
    hero.add_overlay(&bottom_fade);

    show_all_button.set_margin_top(16);
    show_all_button.set_margin_end(24);
    hero.add_overlay(show_all_button);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
    body.add_css_class("okp-home-hero-content");
    body.set_halign(gtk::Align::Start);
    body.set_valign(gtk::Align::Center);
    body.set_hexpand(false);

    let eyebrow_text = match (item.state_kind, is_audio) {
        (HistoryStateKind::Progress, true) => "CONTINUE LISTENING",
        (HistoryStateKind::Progress, false) => "CONTINUE WATCHING",
        _ => "RECENTLY PLAYED",
    };
    let eyebrow = gtk::Label::new(Some(eyebrow_text));
    eyebrow.add_css_class("okp-home-hero-eyebrow");
    eyebrow.set_xalign(0.0);
    body.append(&eyebrow);

    let title = gtk::Label::new(Some(&item.title));
    title.add_css_class("okp-home-hero-title");
    title.set_tooltip_text(Some(&item.title));
    title.set_xalign(0.0);
    title.set_max_width_chars(if narrow_hero { 24 } else { 30 });
    title.set_wrap(true);
    title.set_wrap_mode(pango::WrapMode::WordChar);
    title.set_lines(2);
    title.set_ellipsize(pango::EllipsizeMode::End);
    body.append(&title);

    let loc_label = humanize_location(&item.path, &item.location);
    let meta_text = if item.duration.is_finite() && item.duration > 0.0 {
        format!(
            "{loc_label}  ·  {}",
            okp_core::recents_shelf::runtime_label(item.duration)
        )
    } else {
        loc_label
    };
    let meta = gtk::Label::new(Some(&meta_text));
    meta.add_css_class("okp-home-hero-meta");
    meta.set_xalign(0.0);
    meta.set_width_chars(1);
    meta.set_max_width_chars(36);
    meta.set_ellipsize(pango::EllipsizeMode::Middle);
    body.append(&meta);

    let state_text = clean_state_label(item);
    let show_progress = item.state_kind == HistoryStateKind::Progress
        && item.progress > 0.01
        && item.progress < 0.96;
    if show_progress || !state_text.is_empty() {
        let progress_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        progress_box.add_css_class("okp-home-hero-progress-row");
        progress_box.set_valign(gtk::Align::Center);
        if show_progress {
            let progress = gtk::ProgressBar::new();
            progress.add_css_class("okp-home-hero-progress");
            progress.set_size_request(184, -1);
            progress.set_fraction(item.progress);
            progress.set_valign(gtk::Align::Center);
            progress_box.append(&progress);
        }
        if !state_text.is_empty() {
            let state_label = gtk::Label::new(Some(&state_text));
            state_label.add_css_class("okp-home-hero-state");
            state_label.set_xalign(0.0);
            progress_box.append(&state_label);
        }
        body.append(&progress_box);
    }

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    actions.add_css_class("okp-home-hero-actions");
    actions.set_valign(gtk::Align::Center);

    let action_label = home_hero_action_label(item.state_kind);
    let primary = icon_text_button("okp-media-playback-start-symbolic", action_label);
    primary.add_css_class("okp-home-hero-button");
    primary.set_tooltip_text(Some(&okp_core::playlist::history_key_display(&item.path)));
    let source = item.source();
    let click_state = Rc::clone(&state);
    let click_toast = Rc::clone(&status_toast);
    let click_surface = surface.clone();
    primary.connect_clicked(move |_| {
        if load_history_source(&click_state, source.clone()) {
            click_surface.close_browse();
        } else {
            click_toast.show(MISSING_HISTORY_FILE_NOTICE);
        }
    });
    actions.append(&primary);

    let info_button = gtk::MenuButton::builder()
        .icon_name("okp-dialog-information-symbolic")
        .build();
    info_button.add_css_class("okp-home-hero-circle-button");
    info_button.set_has_frame(false);
    info_button.set_valign(gtk::Align::Center);
    info_button.set_tooltip_text(Some("Media details"));
    let info_popover = gtk::Popover::new();
    info_popover.add_css_class("okp-browse-popover");
    info_popover.set_has_arrow(false);
    let info_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    info_box.add_css_class("okp-history-actions-popover");
    let info_title = gtk::Label::new(Some(&item.title));
    info_title.add_css_class("okp-recent-title");
    info_title.set_xalign(0.0);
    info_title.set_max_width_chars(38);
    info_title.set_ellipsize(pango::EllipsizeMode::End);
    let info_path = gtk::Label::new(Some(&okp_core::playlist::history_key_display(&item.path)));
    info_path.add_css_class("okp-recent-location");
    info_path.set_xalign(0.0);
    info_path.set_max_width_chars(46);
    info_path.set_ellipsize(pango::EllipsizeMode::Middle);
    let info_time = gtk::Label::new(Some(&meta_text));
    info_time.add_css_class("okp-recent-location");
    info_time.set_xalign(0.0);
    info_box.append(&info_title);
    info_box.append(&info_path);
    info_box.append(&info_time);
    info_popover.set_child(Some(&info_box));
    info_button.set_popover(Some(&info_popover));
    actions.append(&info_button);

    let more_button = gtk::MenuButton::builder()
        .icon_name("okp-view-more-symbolic")
        .build();
    more_button.add_css_class("okp-home-hero-circle-button");
    more_button.set_has_frame(false);
    more_button.set_valign(gtk::Align::Center);
    more_button.set_tooltip_text(Some("More actions"));
    let more_popover = gtk::Popover::new();
    more_popover.add_css_class("okp-browse-popover");
    more_popover.set_has_arrow(false);
    let more_list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    more_list.add_css_class("okp-history-actions-popover");
    let hist_btn = history_action_button("okp-document-open-recent-symbolic", "Show in History");
    {
        let m_surf = surface.clone();
        let m_btn = hist_btn.clone();
        let m_state = Rc::clone(&state);
        let m_toast = Rc::clone(&status_toast);
        let m_pop = more_popover.clone();
        hist_btn.connect_clicked(move |_| {
            m_pop.popdown();
            if let Some(win) = m_btn.root().and_downcast::<gtk::ApplicationWindow>() {
                m_surf.show_history(&win, Rc::clone(&m_state), Rc::clone(&m_toast));
            }
        });
    }
    more_list.append(&hist_btn);
    let rm_btn = history_action_button("okp-list-remove-symbolic", "Remove from history");
    {
        let m_surf = surface.clone();
        let m_state = Rc::clone(&state);
        let m_toast = Rc::clone(&status_toast);
        let m_src = item.source();
        let m_pop = more_popover.clone();
        rm_btn.connect_clicked(move |_| {
            m_pop.popdown();
            remove_history_source(&m_surf, &m_state, &m_toast, &m_src);
        });
    }
    more_list.append(&rm_btn);
    more_popover.set_child(Some(&more_list));
    more_button.set_popover(Some(&more_popover));
    actions.append(&more_button);

    body.append(&actions);

    hero.add_overlay(&body);
    hero
}

/// A title-only poster for films with no permitted image. Use a Pango label
/// so initials outside the Latin alphabet get the system's font fallback.
pub(crate) fn movie_placeholder(title: &str) -> gtk::Overlay {
    let (base, top, _) = crate::music_view::sleeve_palette(title, None);
    let frame = gtk::Overlay::new();
    let art = gtk::DrawingArea::new();
    art.set_draw_func(move |_, cr, w, h| {
        let gradient = gtk::cairo::LinearGradient::new(0., 0., f64::from(w), f64::from(h));
        gradient.add_color_stop_rgb(0., top.0, top.1, top.2);
        gradient.add_color_stop_rgb(1., base.0, base.1, base.2);
        let _ = cr.set_source(&gradient);
        let _ = cr.paint();
    });
    frame.set_child(Some(&art));
    let initials = gtk::Label::new(Some(&crate::music_view::sleeve_monogram(title)));
    initials.add_css_class("okp-movie-initials");
    frame.add_overlay(&initials);
    frame
}

fn home_movie_poster_card(
    movie: &crate::jellyfin_view::HomeMovieItem,
    texture: Option<&gdk::Texture>,
    surface: EmptySurface,
) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-recent-card");
    button.add_css_class("okp-home-movie-card");
    button.set_has_frame(false);
    button.set_size_request(HOME_MOVIE_WIDTH, -1);
    button.set_halign(gtk::Align::Start);
    button.set_hexpand(false);
    button.set_valign(gtk::Align::Start);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
    content.set_size_request(HOME_MOVIE_WIDTH, -1);
    content.set_halign(gtk::Align::Start);

    let frame = gtk::Overlay::new();
    frame.add_css_class("okp-home-movie-poster");
    frame.set_size_request(HOME_MOVIE_WIDTH, HOME_MOVIE_HEIGHT);
    frame.set_halign(gtk::Align::Start);
    frame.set_hexpand(false);
    frame.set_overflow(gtk::Overflow::Hidden);

    frame.set_child(Some(&movie_placeholder(&movie.title)));

    if let Some(tex) = texture {
        let pic = gtk::Picture::for_paintable(tex);
        pic.add_css_class("okp-home-movie-picture");
        pic.set_size_request(HOME_MOVIE_WIDTH, HOME_MOVIE_HEIGHT);
        pic.set_can_shrink(true);
        pic.set_content_fit(gtk::ContentFit::Cover);
        frame.add_overlay(&pic);
        frame.set_measure_overlay(&pic, false);
    }

    if let (Some(pos), Some(dur)) = (movie.position, movie.duration)
        && dur > 0.0
        && pos > 1.0
    {
        let frac = pos / dur;
        if (0.01..0.96).contains(&frac) {
            let vignette = gtk::Box::new(gtk::Orientation::Vertical, 0);
            vignette.add_css_class("okp-poster-bottom-vignette");
            vignette.set_hexpand(true);
            vignette.set_vexpand(true);
            vignette.set_can_target(false);
            frame.add_overlay(&vignette);
            frame.set_measure_overlay(&vignette, false);

            let prog = gtk::ProgressBar::new();
            prog.add_css_class("okp-recent-progress");
            prog.set_size_request(HOME_MOVIE_WIDTH - 12, -1);
            prog.set_fraction(frac.clamp(0.02, 0.96));
            prog.set_valign(gtk::Align::End);
            prog.set_halign(gtk::Align::Fill);
            prog.set_margin_start(6);
            prog.set_margin_end(6);
            prog.set_margin_bottom(6);
            frame.add_overlay(&prog);
        }
    }
    content.append(&frame);

    let title = gtk::Label::new(Some(&movie.title));
    title.add_css_class("okp-recent-title");
    title.set_xalign(0.0);
    title.set_width_chars(1);
    title.set_max_width_chars(1);
    title.set_ellipsize(pango::EllipsizeMode::End);
    content.append(&title);

    let mut meta_parts = Vec::new();
    if let Some(year) = movie.year {
        meta_parts.push(year.to_string());
    }
    if let Some(dur) = movie.duration
        && dur > 0.0
    {
        meta_parts.push(okp_core::recents_shelf::runtime_label(dur));
    }
    let meta = gtk::Label::new(Some(&meta_parts.join(" · ")));
    meta.add_css_class("okp-recent-location");
    meta.set_xalign(0.0);
    meta.set_width_chars(1);
    meta.set_max_width_chars(1);
    meta.set_ellipsize(pango::EllipsizeMode::End);
    content.append(&meta);

    button.set_child(Some(&content));
    button.set_tooltip_text(Some(&movie.title));
    let id = movie.id.clone();
    let pos = movie.position.unwrap_or(0.0);
    button.connect_clicked(move |_| {
        surface.library.play_home_movie(id.clone(), pos);
    });
    button
}

fn home_continuation_card(
    item: &HistoryItem,
    surface: EmptySurface,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-recent-card");
    button.add_css_class("okp-home-card");
    button.set_has_frame(false);
    button.set_tooltip_text(Some(&okp_core::playlist::history_key_display(&item.path)));
    button.set_size_request(HOME_CARD_WIDTH, -1);
    button.set_hexpand(false);
    button.set_halign(gtk::Align::Start);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.set_size_request(HOME_CARD_WIDTH, -1);

    let thumb_wrap = gtk::Overlay::new();
    thumb_wrap.add_css_class("okp-home-card-thumb");
    thumb_wrap.set_vexpand(false);
    thumb_wrap.set_valign(gtk::Align::Start);
    thumb_wrap.set_size_request(HOME_CARD_WIDTH, HOME_CARD_HEIGHT);
    thumb_wrap.set_overflow(gtk::Overflow::Hidden);

    let placeholder = gtk::Box::new(gtk::Orientation::Vertical, 0);
    placeholder.add_css_class("okp-history-thumbnail-placeholder");
    placeholder.set_size_request(HOME_CARD_WIDTH, HOME_CARD_HEIGHT);
    let is_audio = okp_core::poster_frame::classify_source(&item.path)
        == okp_core::poster_frame::PosterSource::Audio;
    let icon = gtk::Image::from_icon_name(if is_audio {
        "okp-audio-x-generic-symbolic"
    } else {
        "okp-video-x-generic-symbolic"
    });
    icon.add_css_class("okp-history-thumbnail-icon");
    icon.set_pixel_size(24);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
    icon.set_vexpand(true);
    placeholder.append(&icon);
    thumb_wrap.set_child(Some(&placeholder));

    if let Some(path) = item
        .poster_path
        .as_deref()
        .map(Path::new)
        .filter(|path| path.is_file())
    {
        let picture = gtk::Picture::for_filename(path);
        picture.add_css_class("okp-history-thumbnail-picture");
        picture.set_size_request(HOME_CARD_WIDTH, HOME_CARD_HEIGHT);
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Cover);
        thumb_wrap.add_overlay(&picture);
        thumb_wrap.set_measure_overlay(&picture, false);
    }

    let badge_text = clean_state_label(item);
    let show_progress = item.state_kind == HistoryStateKind::Progress
        && item.progress >= 0.01
        && item.progress < 0.96;
    if show_progress {
        let vignette = gtk::Box::new(gtk::Orientation::Vertical, 0);
        vignette.add_css_class("okp-poster-bottom-vignette");
        vignette.set_hexpand(true);
        vignette.set_vexpand(true);
        vignette.set_can_target(false);
        thumb_wrap.add_overlay(&vignette);
        thumb_wrap.set_measure_overlay(&vignette, false);
    }
    if !badge_text.is_empty() {
        let badge = gtk::Label::new(Some(&badge_text));
        badge.add_css_class("okp-recent-time-left");
        badge.set_halign(gtk::Align::End);
        badge.set_valign(gtk::Align::End);
        badge.set_margin_end(8);
        badge.set_margin_bottom(if show_progress { 12 } else { 8 });
        thumb_wrap.add_overlay(&badge);
    }

    if show_progress {
        let progress = gtk::ProgressBar::new();
        progress.add_css_class("okp-recent-progress");
        progress.set_size_request(HOME_CARD_WIDTH - 12, -1);
        progress.set_fraction(item.progress);
        progress.set_valign(gtk::Align::End);
        progress.set_halign(gtk::Align::Fill);
        progress.set_margin_start(6);
        progress.set_margin_end(6);
        progress.set_margin_bottom(5);
        thumb_wrap.add_overlay(&progress);
    }
    content.append(&thumb_wrap);

    let title = gtk::Label::new(Some(&item.title));
    title.add_css_class("okp-recent-title");
    title.set_xalign(0.0);
    title.set_width_chars(1);
    title.set_max_width_chars(1);
    title.set_ellipsize(pango::EllipsizeMode::End);
    content.append(&title);

    let meta = gtk::Label::new(Some(&humanize_location(&item.path, &item.location)));
    meta.add_css_class("okp-recent-location");
    meta.set_xalign(0.0);
    meta.set_width_chars(1);
    meta.set_max_width_chars(1);
    meta.set_ellipsize(pango::EllipsizeMode::End);
    content.append(&meta);

    button.set_child(Some(&content));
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

/// One Continue-watching card: a fixed-width tile, never a text-shaped one.
///
/// Every part of the card is bounded to [`RECENT_CARD_WIDTH`] so the shelf can lay the cards
/// out on a grid. The thumbnail is a sized frame with its poster as a non-measured overlay
/// child, and both labels carry a Pango bound - see the comment on the title. Layout dictates
/// the text here; the text never dictates layout (#702).
#[allow(dead_code)]
pub(crate) fn recent_card(
    item: &HistoryItem,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-recent-card");
    button.set_has_frame(false);
    button.set_tooltip_text(Some(&okp_core::playlist::history_key_display(&item.path)));
    // A card is exactly this wide however wide its cell turns out to be, so the row stays
    // uniform even where the flow box has leftover width to hand out. This is the invariant
    // the shelf's grid rests on: `scripts/smoke-linux-recents-shelf.sh` asserts it.
    button.set_size_request(RECENT_CARD_WIDTH, -1);
    button.set_hexpand(false);
    // Centered rather than start-aligned inside that cell. The flow box hands every column
    // on a line the same width, so at narrow widths - where only one column fits - a
    // start-aligned card pushed all the leftover into one dead gutter on the right (#716).
    // Centering shares it around the column instead, and at the canonical desktop width the
    // line has no leftover at all, so the designed layout is unchanged.
    button.set_halign(gtk::Align::Center);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.set_size_request(RECENT_CARD_WIDTH, -1);
    let thumbnail = history_thumbnail(item, RECENT_CARD_WIDTH, RECENT_CARD_HEIGHT, false);
    let progress = gtk::ProgressBar::new();
    progress.add_css_class("okp-recent-progress");
    progress.set_size_request(RECENT_CARD_WIDTH, -1);
    progress.set_fraction(item.progress);
    progress.set_valign(gtk::Align::End);
    progress.set_halign(gtk::Align::Fill);
    thumbnail.add_overlay(&progress);
    // One visual language for the state (#776): a finished card says exactly what its
    // History row says, instead of a time-left countdown. The chip container stays the
    // shelf's own so it remains legible over a poster.
    let remaining = gtk::Label::new(Some(if item.state_kind == HistoryStateKind::Finished {
        "✓ Finished"
    } else {
        item.state_label.as_str()
    }));
    remaining.add_css_class("okp-recent-time-left");
    remaining.set_halign(gtk::Align::End);
    remaining.set_valign(gtk::Align::End);
    remaining.set_margin_end(7);
    remaining.set_margin_bottom(9);
    thumbnail.add_overlay(&remaining);
    content.append(&thumbnail);

    let title = gtk::Label::new(Some(&item.title));
    title.add_css_class("okp-recent-title");
    title.set_xalign(0.0);
    title.set_width_chars(1);
    // An ellipsized label still reports its whole text as its natural width - the ellipsis
    // only appears once it is allocated less - so without this Pango bound a long title, or
    // the long path below it, would set the card's width and every card in the shelf would
    // come out a different size (#702).
    title.set_max_width_chars(1);
    title.set_ellipsize(pango::EllipsizeMode::End);
    content.append(&title);
    let location = gtk::Label::new(Some(&item.location));
    location.add_css_class("okp-recent-location");
    location.set_xalign(0.0);
    location.set_width_chars(1);
    location.set_max_width_chars(1);
    location.set_ellipsize(pango::EllipsizeMode::Middle);
    content.append(&location);
    button.set_child(Some(&content));

    let source = item.source();
    button.connect_clicked(move |_| {
        if !load_history_source(&state, source.clone()) {
            status_toast.show(MISSING_HISTORY_FILE_NOTICE);
        }
    });
    button
}

/// What a Recents card and a History row say when their local file has gone away.
const MISSING_HISTORY_FILE_NOTICE: &str = "History file is no longer available";

/// Reopen a persisted History identity through the same load route as its original open.
/// Returns `false` only when a local file disappeared after the History model was built.
pub(crate) fn load_history_source(state: &Rc<RefCell<PlayerState>>, source: PlaylistItem) -> bool {
    match source {
        PlaylistItem::Local(path) if !path.is_file() => false,
        PlaylistItem::Local(path) => {
            load_media_path(state, path);
            true
        }
        PlaylistItem::Url(url) => load_history_url(state, url),
    }
}

#[allow(dead_code)]
fn recent_history_column(
    surface: EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> (gtk::FlowBoxChild, gtk::Button) {
    let button = gtk::Button::from_icon_name("okp-go-next-symbolic");
    button.add_css_class("okp-recents-history-button");
    button.set_tooltip_text(Some("History"));
    button.set_size_request(HISTORY_BUTTON_SIZE, HISTORY_BUTTON_SIZE);
    // The round affordance keeps its own size inside the cell the shelf gives it. Filling
    // would turn it into the cell-sized grey slab #702 reported next to the cards.
    button.set_hexpand(false);
    button.set_vexpand(false);
    button.set_halign(gtk::Align::Center);
    button.set_valign(gtk::Align::Center);
    button.set_margin_start(HISTORY_BUTTON_INSET);
    button.set_margin_end(HISTORY_BUTTON_INSET + WELCOME_SHELF_TRAILING_SPACE);
    let vertical_margin = (RECENT_SHELF_ROW_HEIGHT - HISTORY_BUTTON_SIZE) / 2;
    button.set_margin_top(vertical_margin);
    button.set_margin_bottom(vertical_margin);
    let button_surface = surface.clone();
    let button_parent = parent.clone();
    let button_state = Rc::clone(&state);
    let button_toast = Rc::clone(&status_toast);
    button.connect_clicked(move |_| {
        button_surface.show_history(
            &button_parent,
            Rc::clone(&button_state),
            Rc::clone(&button_toast),
        );
    });

    let child = gtk::FlowBoxChild::new();
    child.set_child(Some(&button));
    (child, button)
}

#[allow(dead_code)]
fn open_file_button(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Button {
    let button = icon_text_button("okp-document-open-symbolic", "Open file…");
    button.add_css_class("okp-idle-primary-button");
    let parent = parent.clone();
    button.connect_clicked(move |_| {
        open_media_dialog(&parent, Rc::clone(&state), Rc::clone(&status_toast))
    });
    button
}

#[allow(dead_code)]
fn open_url_button(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Button {
    let button = icon_text_button("okp-insert-link-symbolic", "Open URL…");
    button.add_css_class("okp-idle-secondary-button");
    let parent = parent.clone();
    button.connect_clicked(move |_| {
        open_url_dialog(&parent, Rc::clone(&state), Rc::clone(&status_toast));
    });
    button
}

pub(crate) struct StudioSidebarWidgets {
    pub(crate) revealer: gtk::Revealer,
    pub(crate) top_bar: gtk::Box,
    pub(crate) toggle_button: gtk::Button,
    pub(crate) home_button: gtk::Button,
    pub(crate) movies_button: gtk::Button,
    pub(crate) music_button: gtk::Button,
    pub(crate) history_button: gtk::Button,
    pub(crate) library_button: gtk::Button,
    pub(crate) jellyfin_dot: gtk::Label,
}

pub(crate) struct IdleNavWidgets {
    pub(crate) bar: gtk::Box,
    pub(crate) top_left_nav: gtk::Box,
    pub(crate) sidebar_toggle_button: gtk::Button,
    pub(crate) back_button: gtk::Button,
    pub(crate) browse_label: gtk::Label,
    pub(crate) center_pills: gtk::Box,
    pub(crate) home_button: gtk::Button,
    pub(crate) movies_button: gtk::Button,
    pub(crate) history_button: gtk::Button,
    pub(crate) return_button: gtk::Button,
    pub(crate) return_label: gtk::Label,
    pub(crate) music_button: gtk::Button,
    pub(crate) library_button: gtk::Button,
    pub(crate) util_library_button: gtk::Button,
    pub(crate) util_search_button: gtk::Button,
    pub(crate) util_queue_button: gtk::Button,
    pub(crate) util_private_button: gtk::ToggleButton,
    pub(crate) settings_button: gtk::Button,
    pub(crate) title: gtk::Label,
    pub(crate) menu_home: gtk::Button,
    pub(crate) menu_movies: gtk::Button,
    pub(crate) menu_music: gtk::Button,
    pub(crate) menu_history: gtk::Button,
    pub(crate) menu_library: gtk::Button,
    pub(crate) menu_separator: gtk::Separator,
}

/// Width the idle top bar leaves free for the window controls drawn over its right edge.
const WINDOW_CONTROLS_RESERVE: i32 = 4 * 36 + 12;

#[derive(Clone, Copy)]
enum ShellGlyphKind {
    Sidebar,
    Home,
    Movies,
    Eye,
}

fn shell_glyph(kind: ShellGlyphKind, size: i32) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(size);
    area.set_content_height(size);
    area.set_size_request(size, size);
    area.set_can_target(false);
    area.set_draw_func(move |area, cr, w, h| {
        let color = area.color();
        let s = f64::min(f64::from(w), f64::from(h)) / 16.0;
        let _ = cr.save();
        cr.translate(
            (f64::from(w) - 16.0 * s) / 2.0,
            (f64::from(h) - 16.0 * s) / 2.0,
        );
        cr.scale(s, s);
        cr.set_source_rgba(
            f64::from(color.red()),
            f64::from(color.green()),
            f64::from(color.blue()),
            f64::from(color.alpha()),
        );
        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_join(cairo::LineJoin::Round);
        cr.set_line_width(1.45);
        match kind {
            ShellGlyphKind::Sidebar => {
                // Rounded rectangle frame + sidebar split line + 2 short nav lines.
                cr.move_to(3.0, 2.5);
                cr.line_to(13.0, 2.5);
                cr.arc(13.0, 4.5, 2.0, -std::f64::consts::FRAC_PI_2, 0.0);
                cr.line_to(15.0, 11.5);
                cr.arc(13.0, 11.5, 2.0, 0.0, std::f64::consts::FRAC_PI_2);
                cr.line_to(3.0, 13.5);
                cr.arc(
                    3.0,
                    11.5,
                    2.0,
                    std::f64::consts::FRAC_PI_2,
                    std::f64::consts::PI,
                );
                cr.line_to(1.0, 4.5);
                cr.arc(
                    3.0,
                    4.5,
                    2.0,
                    std::f64::consts::PI,
                    std::f64::consts::PI * 1.5,
                );
                cr.close_path();
                let _ = cr.stroke();
                cr.move_to(6.0, 2.5);
                cr.line_to(6.0, 13.5);
                let _ = cr.stroke();
                cr.move_to(2.8, 5.5);
                cr.line_to(4.4, 5.5);
                cr.move_to(2.8, 8.0);
                cr.line_to(4.4, 8.0);
                let _ = cr.stroke();
            }
            ShellGlyphKind::Home => {
                cr.move_to(2.0, 7.6);
                cr.line_to(8.0, 2.3);
                cr.line_to(14.0, 7.6);
                let _ = cr.stroke();
                cr.move_to(3.6, 6.4);
                cr.line_to(3.6, 13.5);
                cr.line_to(12.4, 13.5);
                cr.line_to(12.4, 6.4);
                let _ = cr.stroke();
            }
            ShellGlyphKind::Movies => {
                cr.rectangle(2.0, 3.0, 12.0, 10.0);
                let _ = cr.stroke();
                for x in [4.5, 11.5] {
                    cr.move_to(x, 3.0);
                    cr.line_to(x, 13.0);
                }
                for y in [6.3, 9.7] {
                    cr.move_to(2.0, y);
                    cr.line_to(4.5, y);
                    cr.move_to(11.5, y);
                    cr.line_to(14.0, y);
                }
                let _ = cr.stroke();
            }
            ShellGlyphKind::Eye => {
                // Optical 15px match with Lucide search/settings glyphs (x: 2..14, y: 4.5..11.5).
                cr.move_to(2.0, 8.0);
                cr.curve_to(4.1, 4.6, 11.9, 4.6, 14.0, 8.0);
                cr.curve_to(11.9, 11.4, 4.1, 11.4, 2.0, 8.0);
                cr.close_path();
                let _ = cr.stroke();
                cr.arc(8.0, 8.0, 1.75, 0.0, std::f64::consts::TAU);
                let _ = cr.stroke();
            }
        }
        let _ = cr.restore();
    });
    area
}

struct BrowseMenuButtons {
    menu_home: gtk::Button,
    menu_movies: gtk::Button,
    menu_music: gtk::Button,
    menu_history: gtk::Button,
    menu_library: gtk::Button,
    separator: gtk::Separator,
}

fn build_browse_menu_button(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> (gtk::MenuButton, gtk::Label, BrowseMenuButtons) {
    let browse_button = gtk::MenuButton::new();
    browse_button.add_css_class("okp-browse-menu-button");
    browse_button.set_has_frame(false);
    browse_button.set_valign(gtk::Align::Center);
    let inner = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    let label = gtk::Label::new(Some("Browse"));
    label.add_css_class("okp-browse-menu-label");
    let chevron = gtk::Image::from_icon_name("okp-pan-down-symbolic");
    chevron.set_pixel_size(12);
    inner.append(&label);
    inner.append(&chevron);
    browse_button.set_child(Some(&inner));

    let popover = gtk::Popover::new();
    popover.add_css_class("okp-browse-popover");
    popover.set_has_arrow(false);
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 2);
    menu.add_css_class("okp-history-actions-popover");

    let item = |icon_name: &str, text: &str| -> gtk::Button {
        let btn = history_action_button(icon_name, text);
        let pop = popover.clone();
        btn.connect_clicked(move |_| pop.popdown());
        menu.append(&btn);
        btn
    };
    let menu_home = item("okp-go-previous-symbolic", "Home");
    let menu_movies = item("okp-video-x-generic-symbolic", "Movies");
    let menu_music = item("okp-audio-x-generic-symbolic", "Music");
    let menu_history = item("okp-document-open-recent-symbolic", "History");
    let menu_library = item("okp-network-server-symbolic", "Jellyfin Library");
    let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
    menu.append(&separator);

    let open_file = history_action_button("okp-document-open-symbolic", "Open File…");
    {
        let p = parent.clone();
        let st = Rc::clone(&state);
        let toast = Rc::clone(&status_toast);
        let pop = popover.clone();
        open_file.connect_clicked(move |_| {
            pop.popdown();
            open_media_dialog(&p, Rc::clone(&st), Rc::clone(&toast));
        });
    }
    menu.append(&open_file);

    let open_url = history_action_button("okp-insert-link-symbolic", "Open URL / YouTube…");
    {
        let p = parent.clone();
        let st = Rc::clone(&state);
        let toast = Rc::clone(&status_toast);
        let pop = popover.clone();
        open_url.connect_clicked(move |_| {
            pop.popdown();
            open_url_dialog(&p, Rc::clone(&st), Rc::clone(&toast));
        });
    }
    menu.append(&open_url);

    menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let settings_item = history_action_button("okp-emblem-system-symbolic", "Settings…");
    {
        let p = parent.clone();
        let st = Rc::clone(&state);
        let toast = Rc::clone(&status_toast);
        let pop = popover.clone();
        settings_item.connect_clicked(move |_| {
            pop.popdown();
            open_settings_window(&p, Rc::clone(&st), Rc::clone(&toast));
        });
    }
    menu.append(&settings_item);

    popover.set_child(Some(&menu));
    browse_button.set_popover(Some(&popover));
    (
        browse_button,
        label,
        BrowseMenuButtons {
            menu_home,
            menu_movies,
            menu_music,
            menu_history,
            menu_library,
            separator,
        },
    )
}

fn sidebar_nav_row(leading: &impl IsA<gtk::Widget>, title: &str) -> gtk::Button {
    let btn = gtk::Button::new();
    btn.add_css_class("okp-studio-sidebar-row");
    btn.set_has_frame(false);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    leading.as_ref().set_valign(gtk::Align::Center);
    row.append(leading);
    let label = gtk::Label::new(Some(title));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(pango::EllipsizeMode::End);
    row.append(&label);
    btn.set_child(Some(&row));
    btn
}

pub(crate) fn build_studio_sidebar(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> StudioSidebarWidgets {
    let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 0);
    sidebar.add_css_class("okp-studio-sidebar");
    sidebar.set_width_request(204);
    sidebar.set_hexpand(false);
    sidebar.set_vexpand(true);

    // Single sleek 46px header row combining transparent brand mark, title, and collapse toggle.
    let top_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    top_bar.add_css_class("okp-studio-sidebar-topbar");
    top_bar.add_css_class("okp-studio-sidebar-brand");
    top_bar.set_height_request(46);
    top_bar.append(&canonical_brand_mark(22, 18, "okp-sidebar-brand-mark"));
    let brand_title = gtk::Label::new(Some("OK Player"));
    brand_title.add_css_class("okp-studio-sidebar-brand-title");
    brand_title.set_xalign(0.0);
    brand_title.set_hexpand(true);
    top_bar.append(&brand_title);
    let toggle_button = gtk::Button::new();
    toggle_button.add_css_class("okp-top-nav-icon-button");
    toggle_button.set_has_frame(false);
    toggle_button.set_valign(gtk::Align::Center);
    toggle_button.set_tooltip_text(Some("Hide sidebar"));
    toggle_button.set_child(Some(&shell_glyph(ShellGlyphKind::Sidebar, 15)));
    top_bar.append(&toggle_button);
    sidebar.append(&top_bar);

    let nav_list = gtk::Box::new(gtk::Orientation::Vertical, 3);
    nav_list.add_css_class("okp-studio-sidebar-list");

    let home_icon = shell_glyph(ShellGlyphKind::Home, 16);
    home_icon.add_css_class("okp-studio-sidebar-glyph");
    let home_button = sidebar_nav_row(&home_icon, "Home");
    home_button.add_css_class("is-selected");
    nav_list.append(&home_button);

    let movies_icon = shell_glyph(ShellGlyphKind::Movies, 16);
    movies_icon.add_css_class("okp-studio-sidebar-glyph");
    let movies_button = sidebar_nav_row(&movies_icon, "Movies");
    nav_list.append(&movies_button);

    let music_icon = gtk::Image::from_icon_name("okp-audio-x-generic-symbolic");
    music_icon.set_pixel_size(16);
    let music_button = sidebar_nav_row(&music_icon, "Music");
    nav_list.append(&music_button);

    let history_icon = gtk::Image::from_icon_name("okp-document-open-recent-symbolic");
    history_icon.set_pixel_size(16);
    let history_button = sidebar_nav_row(&history_icon, "History");
    nav_list.append(&history_button);

    let collections = gtk::Label::new(Some("Collections"));
    collections.add_css_class("okp-studio-sidebar-section");
    collections.set_xalign(0.0);
    nav_list.append(&collections);

    let lib_icon = gtk::Image::from_icon_name("okp-network-server-symbolic");
    lib_icon.set_pixel_size(16);
    let library_button = sidebar_nav_row(&lib_icon, "Jellyfin");
    let jellyfin_dot = gtk::Label::new(Some("●"));
    jellyfin_dot.add_css_class("okp-sidebar-live-dot");
    jellyfin_dot.set_visible(false);
    if let Some(row_box) = library_button.child().and_downcast::<gtk::Box>() {
        row_box.append(&jellyfin_dot);
    }
    nav_list.append(&library_button);

    let local_icon = gtk::Image::from_icon_name("okp-document-open-symbolic");
    local_icon.set_pixel_size(16);
    let local_button = sidebar_nav_row(&local_icon, "On This Device");
    {
        let p = parent.clone();
        let st = Rc::clone(&state);
        let toast = Rc::clone(&status_toast);
        local_button.connect_clicked(move |_| {
            open_media_dialog(&p, Rc::clone(&st), Rc::clone(&toast));
        });
    }
    nav_list.append(&local_button);

    let scroller = gtk::ScrolledWindow::new();
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_vexpand(true);
    scroller.set_child(Some(&nav_list));
    sidebar.append(&scroller);

    // Bottom footer anchored outside Collections: Open URL… and Settings.
    let footer_divider = gtk::Separator::new(gtk::Orientation::Horizontal);
    footer_divider.add_css_class("okp-studio-sidebar-divider");
    sidebar.append(&footer_divider);

    let footer_list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    footer_list.add_css_class("okp-studio-sidebar-footer");

    let url_icon = gtk::Image::from_icon_name("okp-insert-link-symbolic");
    url_icon.set_pixel_size(15);
    let url_button = sidebar_nav_row(&url_icon, "Open URL…");
    {
        let p = parent.clone();
        let st = Rc::clone(&state);
        let toast = Rc::clone(&status_toast);
        url_button.connect_clicked(move |_| {
            open_url_dialog(&p, Rc::clone(&st), Rc::clone(&toast));
        });
    }
    footer_list.append(&url_button);

    let settings_icon = gtk::Image::from_icon_name("okp-emblem-system-symbolic");
    settings_icon.set_pixel_size(15);
    let settings_button = sidebar_nav_row(&settings_icon, "Settings");
    {
        let p = parent.clone();
        let st = Rc::clone(&state);
        let toast = Rc::clone(&status_toast);
        settings_button.connect_clicked(move |_| {
            open_settings_window(&p, Rc::clone(&st), Rc::clone(&toast));
        });
    }
    footer_list.append(&settings_button);
    sidebar.append(&footer_list);

    let revealer = gtk::Revealer::new();
    revealer.add_css_class("okp-studio-sidebar-revealer");
    revealer.set_hexpand(false);
    revealer.set_transition_type(gtk::RevealerTransitionType::SlideRight);
    revealer.set_transition_duration(if playback_animations_enabled() {
        180
    } else {
        0
    });
    revealer.set_reveal_child(true);
    revealer.set_vexpand(true);
    revealer.set_child(Some(&sidebar));

    StudioSidebarWidgets {
        revealer,
        top_bar,
        toggle_button,
        home_button,
        movies_button,
        music_button,
        history_button,
        library_button,
        jellyfin_dot,
    }
}

pub(crate) fn idle_navigation_bar(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> IdleNavWidgets {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    bar.add_css_class("okp-idle-titlebar");
    bar.add_css_class("okp-top-nav-bar");
    bar.set_hexpand(true);

    let center_box = gtk::CenterBox::new();
    center_box.set_hexpand(true);
    bar.append(&center_box);

    // Top-left cluster (only visible when StudioSidebar is collapsed or on subpages).
    let top_left_nav = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    top_left_nav.set_valign(gtk::Align::Center);

    let back_button = gtk::Button::new();
    back_button.add_css_class("okp-top-nav-back-pill");
    back_button.set_has_frame(false);
    back_button.set_valign(gtk::Align::Center);
    back_button.set_tooltip_text(Some("Back to Home"));
    let back_content = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    let back_icon = gtk::Image::from_icon_name("okp-go-previous-symbolic");
    back_icon.set_pixel_size(14);
    let back_label = gtk::Label::new(Some("Home"));
    back_content.append(&back_icon);
    back_content.append(&back_label);
    back_button.set_child(Some(&back_content));
    back_button.set_visible(false);
    top_left_nav.append(&back_button);

    let sidebar_toggle_button = gtk::Button::new();
    sidebar_toggle_button.add_css_class("okp-top-nav-icon-button");
    sidebar_toggle_button.set_has_frame(false);
    sidebar_toggle_button.set_valign(gtk::Align::Center);
    sidebar_toggle_button.set_tooltip_text(Some("Toggle sidebar"));
    sidebar_toggle_button.set_child(Some(&shell_glyph(ShellGlyphKind::Sidebar, 16)));
    top_left_nav.append(&sidebar_toggle_button);

    let (browse_button, browse_label, menu_btns) =
        build_browse_menu_button(parent, Rc::clone(&state), Rc::clone(&status_toast));
    top_left_nav.append(&browse_button);
    center_box.set_start_widget(Some(&top_left_nav));

    let title = gtk::Label::new(Some("OK Player"));
    title.add_css_class("okp-idle-titlebar-text");
    title.set_visible(false);

    // Keep destinations reachable while a video is parked.
    let center_host = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    center_host.set_hexpand(true);
    center_host.set_halign(gtk::Align::Center);
    center_host.set_valign(gtk::Align::Center);

    let center_pills = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    center_pills.add_css_class("okp-top-nav-pills");
    center_pills.set_valign(gtk::Align::Center);
    center_pills.set_visible(false);

    let home_button = gtk::Button::with_label("Home");
    home_button.add_css_class("okp-top-nav-button");
    home_button.add_css_class("is-selected");
    home_button.set_has_frame(false);
    center_pills.append(&home_button);

    let movies_button = gtk::Button::with_label("Movies");
    movies_button.add_css_class("okp-top-nav-button");
    movies_button.set_has_frame(false);
    center_pills.append(&movies_button);

    let music_button = gtk::Button::with_label("Music");
    music_button.add_css_class("okp-top-nav-button");
    music_button.set_has_frame(false);
    center_pills.append(&music_button);

    let history_button = gtk::Button::with_label("History");
    history_button.add_css_class("okp-top-nav-button");
    history_button.set_has_frame(false);
    center_pills.append(&history_button);

    let library_button = gtk::Button::with_label("Jellyfin");
    library_button.set_tooltip_text(Some("Jellyfin Library"));
    library_button.add_css_class("okp-top-nav-button");
    library_button.set_has_frame(false);
    center_pills.append(&library_button);

    center_host.append(&center_pills);

    let return_button = gtk::Button::new();
    return_button.add_css_class("okp-return-video-pill");
    return_button.set_has_frame(false);
    return_button.set_valign(gtk::Align::Center);
    return_button.set_visible(false);
    return_button.set_tooltip_text(Some("Return to active video"));
    let return_content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let return_icon = gtk::Image::from_icon_name("okp-media-playback-start-symbolic");
    return_icon.set_pixel_size(12);
    let return_label = gtk::Label::new(Some("Back to Video"));
    return_label.set_max_width_chars(22);
    return_label.set_ellipsize(pango::EllipsizeMode::End);
    return_content.append(&return_icon);
    return_content.append(&return_label);
    return_button.set_child(Some(&return_content));
    center_host.append(&return_button);
    center_box.set_center_widget(Some(&center_host));

    let right_cluster = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    right_cluster.set_valign(gtk::Align::Center);

    // Borderless uniform 32x32 ghost toolbar actions with 1px divider before window controls.
    let utility_capsule = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    utility_capsule.add_css_class("okp-top-utility-capsule");
    utility_capsule.set_valign(gtk::Align::Center);

    let util_library_button = gtk::Button::from_icon_name("okp-network-server-symbolic");
    util_library_button.add_css_class("okp-top-capsule-button");
    util_library_button.set_has_frame(false);
    util_library_button.set_tooltip_text(Some("Jellyfin Library"));
    util_library_button.set_visible(false);
    utility_capsule.append(&util_library_button);

    let util_search_button = gtk::Button::from_icon_name("okp-system-search-symbolic");
    util_search_button.add_css_class("okp-top-capsule-button");
    util_search_button.set_has_frame(false);
    util_search_button.set_tooltip_text(Some("Search History"));
    utility_capsule.append(&util_search_button);

    let util_queue_button = gtk::Button::from_icon_name("okp-view-list-symbolic");
    util_queue_button.add_css_class("okp-top-capsule-button");
    util_queue_button.set_has_frame(false);
    util_queue_button.set_tooltip_text(Some("Music & Up Next"));
    util_queue_button.set_visible(false);
    utility_capsule.append(&util_queue_button);

    let util_private_button = gtk::ToggleButton::new();
    util_private_button.add_css_class("okp-top-capsule-button");
    util_private_button.set_has_frame(false);
    util_private_button.set_tooltip_text(Some("Private session"));
    util_private_button.set_child(Some(&shell_glyph(ShellGlyphKind::Eye, 15)));
    utility_capsule.append(&util_private_button);

    right_cluster.append(&utility_capsule);

    let settings_button = gtk::Button::from_icon_name("okp-emblem-system-symbolic");
    settings_button.add_css_class("okp-top-nav-icon-button");
    settings_button.add_css_class("okp-top-settings-button");
    settings_button.set_has_frame(false);
    settings_button.set_valign(gtk::Align::Center);
    settings_button.set_tooltip_text(Some("Settings"));
    {
        let parent = parent.clone();
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        settings_button.connect_clicked(move |_| {
            open_settings_window(&parent, Rc::clone(&state), Rc::clone(&status_toast));
        });
    }
    right_cluster.append(&settings_button);

    let util_divider = gtk::Separator::new(gtk::Orientation::Vertical);
    util_divider.add_css_class("okp-top-nav-divider");
    util_divider.set_valign(gtk::Align::Center);
    right_cluster.append(&util_divider);

    // The window controls (pin, minimize, maximize, close) sit at the right edge above the bar.
    let controls_gap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    controls_gap.add_css_class("okp-top-nav-controls-gap");
    controls_gap.set_size_request(WINDOW_CONTROLS_RESERVE, -1);
    controls_gap.set_can_target(false);
    right_cluster.append(&controls_gap);
    center_box.set_end_widget(Some(&right_cluster));

    IdleNavWidgets {
        bar,
        top_left_nav,
        sidebar_toggle_button,
        back_button,
        browse_label,
        center_pills,
        home_button,
        movies_button,
        history_button,
        return_button,
        return_label,
        music_button,
        library_button,
        util_library_button,
        util_search_button,
        util_queue_button,
        util_private_button,
        settings_button,
        title,
        menu_home: menu_btns.menu_home,
        menu_movies: menu_btns.menu_movies,
        menu_music: menu_btns.menu_music,
        menu_history: menu_btns.menu_history,
        menu_library: menu_btns.menu_library,
        menu_separator: menu_btns.separator,
    }
}

#[allow(dead_code)]
pub(crate) fn idle_titlebar() -> gtk::Box {
    let titlebar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    titlebar.add_css_class("okp-idle-titlebar");
    let mark = canonical_brand_mark(20, 11, "okp-idle-titlebar-mark");
    titlebar.append(&mark);
    let title = gtk::Label::new(Some("OK Player"));
    title.add_css_class("okp-idle-titlebar-text");
    titlebar.append(&title);
    titlebar
}

pub(crate) struct IdleFooterWidgets {
    pub(crate) footer: gtk::Box,
    pub(crate) left: gtk::Button,
    pub(crate) left_icon: gtk::Image,
    pub(crate) left_label: gtk::Label,
    pub(crate) open_file: gtk::Button,
    pub(crate) open_url: gtk::Button,
    pub(crate) drop_hint: gtk::Label,
    pub(crate) hint_sep: gtk::Separator,
    pub(crate) status: gtk::Label,
}

pub(crate) fn idle_footer_widgets() -> (gtk::Box, gtk::Button, gtk::Image, gtk::Label, gtk::Label) {
    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    footer.add_css_class("okp-idle-footer");
    let left = gtk::Button::new();
    left.add_css_class("okp-idle-footer-button");
    left.set_has_frame(false);
    let left_content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let icon = gtk::Image::from_icon_name("okp-go-previous-symbolic");
    icon.set_pixel_size(13);
    let label = gtk::Label::new(Some("Home"));
    label.set_ellipsize(pango::EllipsizeMode::End);
    left_content.append(&icon);
    left_content.append(&label);
    left.set_child(Some(&left_content));
    left.set_visible(false);
    footer.append(&left);

    let status = gtk::Label::new(Some("Recording history"));
    status.add_css_class("okp-idle-footer-status");
    status.set_ellipsize(pango::EllipsizeMode::End);
    footer.append(&status);
    (footer, left, icon, label, status)
}

pub(crate) fn idle_footer_shell_widgets(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> IdleFooterWidgets {
    let (footer, left, left_icon, left_label, status) = idle_footer_widgets();

    left.set_valign(gtk::Align::Center);
    status.set_valign(gtk::Align::Center);

    let open_file = icon_text_button("okp-document-open-symbolic", "Open File…");
    open_file.add_css_class("okp-footer-pill-button");
    open_file.set_has_frame(false);
    open_file.set_valign(gtk::Align::Center);
    {
        let of_parent = parent.clone();
        let of_state = Rc::clone(&state);
        let of_toast = Rc::clone(&status_toast);
        open_file.connect_clicked(move |_| {
            open_media_dialog(&of_parent, Rc::clone(&of_state), Rc::clone(&of_toast));
        });
    }
    footer.prepend(&open_file);

    let open_url = icon_text_button("okp-insert-link-symbolic", "Open URL…");
    open_url.add_css_class("okp-footer-pill-button");
    open_url.set_has_frame(false);
    open_url.set_valign(gtk::Align::Center);
    {
        let ou_parent = parent.clone();
        let ou_state = Rc::clone(&state);
        let ou_toast = Rc::clone(&status_toast);
        open_url.connect_clicked(move |_| {
            open_url_dialog(&ou_parent, Rc::clone(&ou_state), Rc::clone(&ou_toast));
        });
    }
    footer.insert_child_after(&open_url, Some(&open_file));

    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    footer.insert_child_after(&spacer, Some(&left));

    let drop_hint = gtk::Label::new(Some("Drop a video here"));
    drop_hint.add_css_class("okp-idle-footer-status");
    drop_hint.set_valign(gtk::Align::Center);
    drop_hint.set_ellipsize(pango::EllipsizeMode::End);
    footer.insert_child_after(&drop_hint, Some(&spacer));

    let hint_sep = gtk::Separator::new(gtk::Orientation::Vertical);
    hint_sep.add_css_class("okp-footer-divider");
    hint_sep.set_valign(gtk::Align::Center);
    footer.insert_child_after(&hint_sep, Some(&drop_hint));

    let settings = gtk::Button::from_icon_name("okp-emblem-system-symbolic");
    settings.add_css_class("okp-idle-footer-button");
    settings.set_has_frame(false);
    settings.set_valign(gtk::Align::Center);
    settings.set_tooltip_text(Some("Settings"));
    let settings_parent = parent.clone();
    settings.connect_clicked(move |_| {
        open_settings_window(
            &settings_parent,
            Rc::clone(&state),
            Rc::clone(&status_toast),
        );
    });
    footer.append(&settings);

    IdleFooterWidgets {
        footer,
        left,
        left_icon,
        left_label,
        open_file,
        open_url,
        drop_hint,
        hint_sep,
        status,
    }
}

fn history_surface_model(state: &Rc<RefCell<PlayerState>>) -> HistorySurfaceModel {
    let state = state.borrow();
    let preview = env::var("OKP_HISTORY_STATE").ok();
    // The session store lists the page, media that is gone included (shown as Missing).
    let (mut items, _) = state.history.page_rows("", None);
    let read_failed = preview.as_deref() == Some("error") || state.history.read_failed();
    let cleared = preview.as_deref() == Some("cleared") || state.history.was_cleared();
    let no_match = preview.as_deref() == Some("no-match");
    if matches!(
        preview.as_deref(),
        Some("empty") | Some("cleared") | Some("error")
    ) {
        items.clear();
    }
    // Share the same cached posters and generation queue as the welcome shelf. Private
    // sessions expose cached posters but enqueue no new generation work. Missing media has
    // no frame to show or generate.
    project_available_posters(&mut items, state.private_session);
    HistorySurfaceModel {
        items,
        private_session: state.private_session,
        retention: state.settings.history_retention(),
        read_failed,
        cleared,
        no_match,
    }
}

fn project_available_posters(rows: &mut [HistoryPageRow], private_session: bool) {
    let mut available: Vec<HistoryItem> = rows
        .iter()
        .filter(|row| row.available)
        .map(|row| row.item.clone())
        .collect();
    crate::thumbnails::project_posters(&mut available, private_session);
    let mut projected = available.into_iter();
    for row in rows.iter_mut() {
        if row.available {
            if let Some(item) = projected.next() {
                row.item = item;
            }
        } else {
            row.item.poster_path = None;
        }
    }
}

fn history_loading_page() -> gtk::ScrolledWindow {
    let (page, content) = history_page_shell();
    let rows = gtk::Box::new(gtk::Orientation::Vertical, 0);
    rows.add_css_class("okp-history-loading");
    let caption = gtk::Box::new(gtk::Orientation::Vertical, 0);
    caption.add_css_class("okp-history-skeleton-caption");
    rows.append(&caption);
    for _ in 0..7 {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 13);
        row.add_css_class("okp-history-skeleton-row");
        let thumb = gtk::Box::new(gtk::Orientation::Vertical, 0);
        thumb.add_css_class("okp-history-skeleton-thumb");
        row.append(&thumb);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 7);
        text.set_hexpand(true);
        let line1 = gtk::Box::new(gtk::Orientation::Vertical, 0);
        line1.add_css_class("okp-history-skeleton-line-1");
        let line2 = gtk::Box::new(gtk::Orientation::Vertical, 0);
        line2.add_css_class("okp-history-skeleton-line-2");
        text.append(&line1);
        text.append(&line2);
        row.append(&text);
        rows.append(&row);
    }
    content.append(&rows);
    page
}

fn history_page(
    surface: EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    model: HistorySurfaceModel,
) -> gtk::ScrolledWindow {
    let (page, content) = history_page_shell();

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    header.add_css_class("okp-history-header");
    let back = gtk::Button::from_icon_name("okp-go-previous-symbolic");
    back.add_css_class("okp-history-back-button");
    back.set_has_frame(false);
    back.set_tooltip_text(Some("Back to Home"));
    back.set_visible(false);
    let back_surface = surface.clone();
    back.connect_clicked(move |_| back_surface.show_welcome());
    header.append(&back);

    let win_w = if parent.width() > 0 {
        parent.width()
    } else {
        parent.default_width()
    };
    let narrow_history = win_w < 560;
    let title_stack = gtk::Box::new(gtk::Orientation::Vertical, 2);
    title_stack.set_hexpand(!narrow_history);
    title_stack.set_valign(gtk::Align::Center);
    title_stack.set_visible(!narrow_history);
    let heading = gtk::Label::new(Some("History"));
    heading.add_css_class("okp-library-heading");
    heading.set_xalign(0.0);
    title_stack.append(&heading);
    let subtitle = gtk::Label::new(Some(&history_format::retention_summary(model.retention)));
    subtitle.add_css_class("okp-history-subtitle");
    subtitle.set_xalign(0.0);
    title_stack.append(&subtitle);
    header.append(&title_stack);

    let search = chrome_search_entry();
    search.add_css_class("okp-history-search");
    search.set_valign(gtk::Align::Center);
    search.set_placeholder_text(Some("Search history"));
    if narrow_history {
        header.set_spacing(6);
        search.set_hexpand(true);
        search.set_width_chars(4);
        search.add_css_class("is-narrow");
    } else if win_w < 1160 {
        header.set_spacing(8);
        search.set_hexpand(false);
        search.set_size_request(196, -1);
    } else {
        search.set_hexpand(false);
        search.set_size_request(260, -1);
    }
    header.append(&search);
    let startup_list = env::var("OKP_OPEN_HISTORY_ON_STARTUP")
        .ok()
        .is_some_and(|v| v.eq_ignore_ascii_case("list"));
    let initial_covers = !narrow_history && !startup_list;
    let view_mode = Rc::new(Cell::new(initial_covers)); // true = Covers grid, false = List
    let view_toggle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    view_toggle.add_css_class("okp-settings-segmented");
    view_toggle.set_valign(gtk::Align::Center);
    let covers_btn = gtk::Button::with_label("Covers");
    covers_btn.add_css_class("okp-settings-segment-button");
    if initial_covers {
        covers_btn.add_css_class("is-selected");
    }
    covers_btn.set_has_frame(false);
    let list_btn = gtk::Button::with_label("List");
    list_btn.add_css_class("okp-settings-segment-button");
    if !initial_covers {
        list_btn.add_css_class("is-selected");
    }
    list_btn.set_has_frame(false);
    view_toggle.append(&covers_btn);
    view_toggle.append(&list_btn);
    view_toggle.set_visible(!narrow_history);
    header.append(&view_toggle);
    content.append(&header);

    let filter_kind = Rc::new(Cell::new(HistoryFilterKind::All));
    let filter_bar = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    filter_bar.add_css_class("okp-history-filter-bar");
    let filter_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    filter_row.add_css_class("okp-history-filter-row");
    filter_row.set_hexpand(true);
    let mut filter_buttons = Vec::new();
    for (kind, label_text) in [
        (HistoryFilterKind::All, "All"),
        (HistoryFilterKind::Videos, "Videos"),
        (HistoryFilterKind::YouTube, "YouTube"),
        (HistoryFilterKind::Audio, "Audio"),
        (HistoryFilterKind::Finished, "Finished"),
    ] {
        let chip = gtk::Button::with_label(label_text);
        chip.add_css_class("okp-history-filter-chip");
        chip.set_has_frame(false);
        if kind == HistoryFilterKind::All {
            chip.add_css_class("is-selected");
        }
        filter_row.append(&chip);
        filter_buttons.push((kind, chip));
    }
    filter_bar.append(&filter_row);
    content.append(&filter_bar);
    let divider = gtk::Separator::new(gtk::Orientation::Horizontal);
    divider.add_css_class("okp-history-divider");
    content.append(&divider);

    if model.private_session && !model.read_failed && !model.items.is_empty() {
        let banner = gtk::Label::new(Some(
            "Private mode — new opens aren’t being recorded. Your existing history is still here.",
        ));
        banner.add_css_class("okp-history-private-banner");
        banner.set_wrap(true);
        banner.set_xalign(0.0);
        content.append(&banner);
    }

    if model.read_failed {
        content.append(&history_error_state(state, status_toast));
        return page;
    }
    if model.items.is_empty() {
        // Search, view and filter controls promise results that do not exist yet.
        search.set_visible(false);
        view_toggle.set_visible(false);
        filter_bar.set_visible(false);
        divider.set_visible(false);
        content.append(&history_empty_page(
            model.cleared,
            surface.clone(),
            parent,
            Rc::clone(&state),
            Rc::clone(&status_toast),
        ));
        return page;
    }
    if model.no_match {
        content.append(&history_no_matches_state());
        return page;
    }

    let rows_host = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let all_items = Rc::new(model.items);
    let render_rows = Rc::new({
        let rows_host = rows_host.clone();
        let all_items = Rc::clone(&all_items);
        let state = Rc::clone(&state);
        let parent = parent.clone();
        let status_toast = Rc::clone(&status_toast);
        let view_mode = Rc::clone(&view_mode);
        let filter_kind = Rc::clone(&filter_kind);
        move |query: &str| {
            render_history_rows(
                &rows_host,
                &all_items,
                query,
                filter_kind.get(),
                view_mode.get(),
                surface.clone(),
                Rc::clone(&state),
                &parent,
                Rc::clone(&status_toast),
            );
        }
    });

    for (kind, chip) in &filter_buttons {
        let selected_kind = *kind;
        let fk = Rc::clone(&filter_kind);
        let render = Rc::clone(&render_rows);
        let s = search.clone();
        let all_chips: Vec<_> = filter_buttons
            .iter()
            .map(|(k, b)| (*k, b.clone()))
            .collect();
        chip.connect_clicked(move |_| {
            fk.set(selected_kind);
            for (k, btn) in &all_chips {
                if *k == selected_kind {
                    btn.add_css_class("is-selected");
                } else {
                    btn.remove_css_class("is-selected");
                }
            }
            render(s.text().as_str());
        });
    }

    {
        let render_covers = Rc::clone(&render_rows);
        let vm = Rc::clone(&view_mode);
        let cb = covers_btn.clone();
        let lb = list_btn.clone();
        let s = search.clone();
        covers_btn.connect_clicked(move |_| {
            vm.set(true);
            cb.add_css_class("is-selected");
            lb.remove_css_class("is-selected");
            render_covers(s.text().as_str());
        });
    }
    {
        let render_list = Rc::clone(&render_rows);
        let vm = Rc::clone(&view_mode);
        let cb = covers_btn.clone();
        let lb = list_btn.clone();
        let s = search.clone();
        list_btn.connect_clicked(move |_| {
            vm.set(false);
            lb.add_css_class("is-selected");
            cb.remove_css_class("is-selected");
            render_list(s.text().as_str());
        });
    }

    let render_changed = Rc::clone(&render_rows);
    search.connect_search_changed(move |entry| render_changed(entry.text().as_str()));
    render_rows("");
    content.append(&rows_host);
    page
}

fn history_page_shell() -> (gtk::ScrolledWindow, gtk::Box) {
    let scroller = gtk::ScrolledWindow::new();
    scroller.add_css_class("okp-history-scroller");
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_hexpand(true);
    scroller.set_vexpand(true);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.add_css_class("okp-history-page");
    content.set_halign(gtk::Align::Fill);
    let page = HistoryPage::new(&content);
    page.set_hexpand(true);
    scroller.set_child(Some(&page));
    (scroller, content)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryFilterKind {
    All,
    Videos,
    YouTube,
    Audio,
    Finished,
}

#[allow(clippy::too_many_arguments)]
fn render_history_rows(
    host: &gtk::Box,
    items: &[HistoryPageRow],
    query: &str,
    filter_kind: HistoryFilterKind,
    covers_grid: bool,
    surface: EmptySurface,
    state: Rc<RefCell<PlayerState>>,
    parent: &gtk::ApplicationWindow,
    status_toast: Rc<StatusToast>,
) {
    clear_box(host);
    let query = query.trim().to_lowercase();
    let filtered = items
        .iter()
        .filter(|row| {
            let matches_query = query.is_empty()
                || row.item.title.to_lowercase().contains(&query)
                || row.item.location.to_lowercase().contains(&query);
            if !matches_query {
                return false;
            }
            match filter_kind {
                HistoryFilterKind::All => true,
                HistoryFilterKind::Audio => {
                    okp_core::poster_frame::classify_source(&row.item.path)
                        == okp_core::poster_frame::PosterSource::Audio
                }
                HistoryFilterKind::YouTube => {
                    row.item.path.contains("youtube.com")
                        || row.item.path.contains("youtu.be")
                        || row.item.location.eq_ignore_ascii_case("YouTube")
                }
                HistoryFilterKind::Videos => {
                    okp_core::poster_frame::classify_source(&row.item.path)
                        != okp_core::poster_frame::PosterSource::Audio
                }
                HistoryFilterKind::Finished => row.item.state_kind == HistoryStateKind::Finished,
            }
        })
        .collect::<Vec<_>>();
    if filtered.is_empty() {
        host.append(&history_no_matches_state());
        return;
    }
    let append_group = |target: &gtk::Box, group: &[&HistoryPageRow]| {
        if covers_grid {
            let win_w = if parent.width() > 0 {
                parent.width()
            } else {
                parent.default_width()
            };
            let sidebar_w = if win_w >= STUDIO_SIDEBAR_BREAKPOINT && surface.sidebar_open.get() {
                204
            } else {
                0
            };
            let avail_w =
                (history_page_width((win_w - sidebar_w).max(320)) - 72).max(HOME_CARD_WIDTH);
            let cols = compute_grid_columns(avail_w, HOME_CARD_WIDTH, 16, 6);
            let grid = gtk::Grid::new();
            grid.add_css_class("okp-recents-shelf");
            grid.add_css_class("okp-history-cover-grid");
            grid.set_vexpand(false);
            grid.set_valign(gtk::Align::Start);
            grid.set_column_spacing(16);
            grid.set_row_spacing(18);
            grid.set_column_homogeneous(false);
            grid.set_halign(gtk::Align::Start);
            grid.set_hexpand(false);
            for (idx, row) in group.iter().enumerate() {
                let card = home_continuation_card(
                    &row.item,
                    surface.clone(),
                    Rc::clone(&state),
                    Rc::clone(&status_toast),
                );
                grid.attach(&card, (idx as i32) % cols, (idx as i32) / cols, 1, 1);
            }
            target.append(&grid);
        } else {
            for row in group {
                target.append(&history_row(
                    row,
                    surface.clone(),
                    Rc::clone(&state),
                    parent,
                    Rc::clone(&status_toast),
                ));
            }
        }
    };
    if !query.is_empty() || filter_kind != HistoryFilterKind::All {
        let caption = gtk::Label::new(Some(&format!(
            "{} result{}",
            filtered.len(),
            if filtered.len() == 1 { "" } else { "s" }
        )));
        caption.add_css_class("okp-history-result-caption");
        caption.set_xalign(0.0);
        host.append(&caption);
        append_group(host, &filtered);
        return;
    }

    let now = local_datetime(unix_now()).unwrap_or_else(fallback_local_datetime);
    for bucket in [
        HistoryBucket::Today,
        HistoryBucket::Yesterday,
        HistoryBucket::EarlierThisWeek,
        HistoryBucket::Earlier,
    ] {
        let bucket_items = filtered
            .iter()
            .copied()
            .filter(|row| {
                local_datetime(row.item.updated_at_unix)
                    .is_some_and(|when| history_format::bucket_for(when, now) == bucket)
            })
            .collect::<Vec<_>>();
        if bucket_items.is_empty() {
            continue;
        }
        let header = gtk::Label::new(Some(history_format::bucket_header(bucket)));
        header.add_css_class("okp-history-bucket");
        header.set_xalign(0.0);
        host.append(&header);
        append_group(host, &bucket_items);
    }
    // The header already states how long history is kept.
    let end = gtk::Label::new(Some("End of history"));
    end.add_css_class("okp-history-end-cap");
    host.append(&end);
}

fn history_row(
    row: &HistoryPageRow,
    surface: EmptySurface,
    state: Rc<RefCell<PlayerState>>,
    parent: &gtk::ApplicationWindow,
    status_toast: Rc<StatusToast>,
) -> gtk::Overlay {
    let item = &row.item;
    let button = gtk::Button::new();
    button.add_css_class("okp-history-row");
    button.set_has_frame(false);
    button.set_hexpand(true);
    button.set_size_request(-1, HISTORY_ROW_MIN_HEIGHT);
    button.set_tooltip_text(Some(&okp_core::playlist::history_key_display(&item.path)));

    let content = gtk::Box::new(gtk::Orientation::Horizontal, 13);
    content.append(&if row.available {
        history_thumbnail(item, 64, 36, item.state_kind == HistoryStateKind::Finished)
    } else {
        missing_thumbnail(64, 36)
    });
    let text = gtk::Box::new(gtk::Orientation::Vertical, 3);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    let title = gtk::Label::new(Some(&item.title));
    title.add_css_class("okp-history-row-title");
    title.set_xalign(0.0);
    title.set_width_chars(1);
    title.set_ellipsize(pango::EllipsizeMode::End);
    title.set_tooltip_text(Some(&item.title));
    text.append(&title);
    let location = gtk::Label::new(Some(&humanize_location(&item.path, &item.location)));
    location.add_css_class("okp-history-row-location");
    location.set_xalign(0.0);
    location.set_width_chars(1);
    location.set_ellipsize(pango::EllipsizeMode::End);
    location.set_tooltip_text(Some(&okp_core::playlist::history_key_display(&item.path)));
    text.append(&location);
    content.append(&text);

    let right = gtk::Box::new(gtk::Orientation::Vertical, 5);
    right.set_halign(gtk::Align::End);
    right.set_valign(gtk::Align::Center);
    right.set_size_request(HISTORY_METADATA_WIDTH, -1);
    right.set_margin_end(36);
    let when = local_datetime(item.updated_at_unix)
        .map(|value| history_format::when_label(value, fallback_local_datetime()))
        .unwrap_or_else(|| "Opened previously".to_owned());
    let when = gtk::Label::new(Some(&when));
    when.add_css_class("okp-history-row-when");
    when.set_hexpand(true);
    when.set_xalign(1.0);
    right.append(&when);
    match item.state_kind {
        // The media is gone: it cannot be resumed, only removed from History.
        _ if !row.available => {
            let state_label = gtk::Label::new(Some("Missing"));
            state_label.add_css_class("okp-history-barely-label");
            state_label.add_css_class("okp-history-missing-label");
            state_label.set_hexpand(true);
            state_label.set_xalign(1.0);
            right.append(&state_label);
        }
        HistoryStateKind::Finished => {
            let state_label = gtk::Label::new(Some("✓ Finished"));
            state_label.add_css_class("okp-history-finished-chip");
            state_label.set_halign(gtk::Align::End);
            right.append(&state_label);
        }
        HistoryStateKind::Progress => {
            let state_label = gtk::Label::new(Some(&item.state_label));
            state_label.add_css_class("okp-history-progress-label");
            state_label.set_hexpand(true);
            state_label.set_xalign(1.0);
            right.append(&state_label);
        }
        HistoryStateKind::Barely => {
            let state_label = gtk::Label::new(Some(&item.state_label));
            state_label.add_css_class("okp-history-barely-label");
            state_label.set_hexpand(true);
            state_label.set_xalign(1.0);
            right.append(&state_label);
        }
    }
    content.append(&right);
    button.set_child(Some(&content));
    if !row.available {
        button.add_css_class("is-missing");
        button.set_sensitive(false);
    }

    let source = item.source();
    let play_state = Rc::clone(&state);
    let play_parent = parent.clone();
    let play_toast = Rc::clone(&status_toast);
    let play_surface = surface.clone();
    button.connect_clicked(move |_| {
        if !load_history_source(&play_state, source.clone()) {
            play_toast.show(MISSING_HISTORY_FILE_NOTICE);
            return;
        }
        play_surface.close_browse();
        play_parent.present();
    });

    let overlay = gtk::Overlay::new();
    overlay.add_css_class("okp-history-row-wrap");
    overlay.set_child(Some(&button));

    let actions = gtk::MenuButton::builder()
        .icon_name("okp-view-more-symbolic")
        .build();
    actions.add_css_class("okp-history-row-actions");
    actions.set_has_frame(false);
    actions.set_tooltip_text(Some("History actions"));
    actions.set_halign(gtk::Align::End);
    actions.set_valign(gtk::Align::Center);
    actions.set_margin_end(8);

    let action_list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    action_list.add_css_class("okp-history-actions-popover");
    let popover = gtk::Popover::new();
    popover.add_css_class("okp-browse-popover");
    popover.set_has_arrow(false);
    popover.set_child(Some(&action_list));

    let commands = okp_core::history::history_row_commands(&item.source());
    if commands.contains(&okp_core::history::HistoryRowCommand::SaveVideo) {
        let save = history_action_button("okp-go-down-symbolic", "Save video…");
        let save_parent = parent.clone();
        let save_state = Rc::clone(&state);
        let save_toast = Rc::clone(&status_toast);
        let save_source = item.source();
        let save_title = item.title.clone();
        let save_popover = popover.clone();
        save.connect_clicked(move |_| {
            save_popover.popdown();
            if let PlaylistItem::Url(url) = &save_source {
                start_save_video(
                    &save_parent,
                    Rc::clone(&save_state),
                    Rc::clone(&save_toast),
                    url.clone(),
                    Some(save_title.clone()),
                );
            }
        });
        action_list.append(&save);
    }
    if commands.contains(&okp_core::history::HistoryRowCommand::RemoveFromHistory) {
        let remove = history_action_button("okp-list-remove-symbolic", "Remove from history");
        let remove_surface = surface.clone();
        let remove_state = Rc::clone(&state);
        let remove_toast = Rc::clone(&status_toast);
        let remove_source = item.source();
        let remove_popover = popover.clone();
        remove.connect_clicked(move |_| {
            remove_popover.popdown();
            remove_history_source(
                &remove_surface,
                &remove_state,
                &remove_toast,
                &remove_source,
            );
        });
        action_list.append(&remove);
    }
    if commands.contains(&okp_core::history::HistoryRowCommand::MoveToTrash) {
        let trash = history_action_button("okp-edit-clear-symbolic", "Move to Trash…");
        let trash_surface = surface;
        let trash_parent = parent.clone();
        let trash_state = Rc::clone(&state);
        let trash_toast = Rc::clone(&status_toast);
        let trash_source = item.source();
        let trash_popover = popover.clone();
        trash.connect_clicked(move |_| {
            trash_popover.popdown();
            open_move_to_trash_dialog(
                trash_surface.clone(),
                &trash_parent,
                Rc::clone(&trash_state),
                Rc::clone(&trash_toast),
                trash_source.clone(),
            );
        });
        action_list.append(&trash);
    }
    actions.set_popover(Some(&popover));
    overlay.add_overlay(&actions);
    overlay
}

pub(crate) fn history_action_button(icon_name: &str, label: &str) -> gtk::Button {
    let button = menu_action_button(icon_name, label);
    button.add_css_class("okp-history-menu-action");
    button
}

fn history_thumbnail(item: &HistoryItem, width: i32, height: i32, finished: bool) -> gtk::Overlay {
    let overlay = gtk::Overlay::new();
    overlay.add_css_class("okp-history-thumbnail");
    overlay.set_overflow(gtk::Overflow::Hidden);
    if finished {
        overlay.add_css_class("is-finished");
    }
    overlay.set_size_request(width, height);
    let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    frame.add_css_class("okp-history-thumbnail-placeholder");
    frame.set_size_request(width, height);
    let is_audio = okp_core::poster_frame::classify_source(&item.path)
        == okp_core::poster_frame::PosterSource::Audio;
    let placeholder = gtk::Image::from_icon_name(if is_audio {
        "okp-audio-x-generic-symbolic"
    } else {
        "okp-video-x-generic-symbolic"
    });
    placeholder.add_css_class("okp-history-thumbnail-icon");
    placeholder.set_pixel_size(if width <= 64 { 16 } else { 24 });
    placeholder.set_halign(gtk::Align::Center);
    placeholder.set_valign(gtk::Align::Center);
    placeholder.set_vexpand(true);
    frame.append(&placeholder);
    overlay.set_child(Some(&frame));
    if let Some(path) = item
        .poster_path
        .as_deref()
        .map(Path::new)
        .filter(|path| path.is_file())
    {
        let picture = gtk::Picture::for_filename(path);
        picture.add_css_class("okp-history-thumbnail-picture");
        picture.set_size_request(width, height);
        picture.set_can_shrink(true);
        // Both the welcome card and the History row fill their (16:9) frame with the same
        // cover crop, so a poster reads identically on either surface.
        picture.set_content_fit(gtk::ContentFit::Cover);
        overlay.add_overlay(&picture);
    }
    if item.state_kind == HistoryStateKind::Progress {
        let progress = gtk::ProgressBar::new();
        progress.add_css_class("okp-history-thumb-progress");
        progress.set_size_request(width, -1);
        progress.set_fraction(item.progress);
        progress.set_valign(gtk::Align::End);
        progress.set_halign(gtk::Align::Fill);
        overlay.add_overlay(&progress);
    }
    overlay
}

/// The thumbnail of a row whose media is gone: a warning in place of the frame.
fn missing_thumbnail(width: i32, height: i32) -> gtk::Overlay {
    let overlay = gtk::Overlay::new();
    overlay.add_css_class("okp-history-thumbnail");
    overlay.set_overflow(gtk::Overflow::Hidden);
    overlay.add_css_class("is-missing");
    overlay.set_size_request(width, height);
    let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    frame.add_css_class("okp-history-thumbnail-placeholder");
    frame.set_size_request(width, height);
    let icon = gtk::Image::from_icon_name("okp-dialog-warning-symbolic");
    icon.add_css_class("okp-history-thumbnail-icon");
    icon.set_pixel_size(16);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
    frame.append(&icon);
    overlay.set_child(Some(&frame));
    overlay
}

fn history_error_state(state: Rc<RefCell<PlayerState>>, status_toast: Rc<StatusToast>) -> gtk::Box {
    let card = history_state_card(
        "okp-dialog-warning-symbolic",
        "Couldn’t read your history just now",
        "The history file may be temporarily unavailable or damaged.",
    );
    let retry = gtk::Button::with_label("Retry");
    retry.add_css_class("okp-history-state-button");
    retry.set_halign(gtk::Align::Center);
    retry.connect_clicked(move |_| {
        state.borrow_mut().history.retry_read();
        status_toast.show("History reloaded");
    });
    card.append(&retry);
    card
}

/// An empty History: what it will hold, and the ways to open something now.
fn history_empty_page(
    cleared: bool,
    surface: EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    page.add_css_class("okp-history-empty-page");
    page.set_valign(gtk::Align::Center);
    page.set_hexpand(true);
    let card = history_empty_state(cleared);
    card.add_css_class("is-roomy");
    page.append(&card);
    let tiles = start_action_tiles(surface, parent, state, status_toast, true);
    tiles.set_halign(gtk::Align::Fill);
    tiles.set_margin_start(24);
    tiles.set_margin_end(24);
    page.append(&tiles);
    page
}

fn history_empty_state(cleared: bool) -> gtk::Box {
    history_state_card(
        "okp-document-open-recent-symbolic",
        if cleared {
            "History cleared"
        } else {
            "Nothing here yet"
        },
        if cleared {
            "Nothing left to show. New files you open will start a fresh history."
        } else {
            "Every video, song and link you open appears here, with where you stopped."
        },
    )
}

fn history_no_matches_state() -> gtk::Box {
    history_state_card(
        "okp-edit-find-symbolic",
        "No matches",
        "Nothing in your history matches this search.",
    )
}

fn history_state_card(icon_name: &str, title: &str, body: &str) -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 11);
    card.add_css_class("okp-history-state-card");
    card.set_halign(gtk::Align::Center);
    let icon_wrap = gtk::Box::new(gtk::Orientation::Vertical, 0);
    icon_wrap.add_css_class("okp-history-state-icon-wrap");
    // Keep the centered glyph expanding inside the square, not into the whole viewport.
    icon_wrap.set_vexpand(false);
    icon_wrap.set_valign(gtk::Align::Center);
    icon_wrap.set_size_request(54, 54);
    icon_wrap.set_halign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(22);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
    // Fill the tile so the glyph centres in it instead of resting on its top edge.
    icon.set_vexpand(true);
    icon_wrap.append(&icon);
    card.append(&icon_wrap);
    let title = gtk::Label::new(Some(title));
    title.add_css_class("okp-history-state-title");
    card.append(&title);
    let body = gtk::Label::new(Some(body));
    body.add_css_class("okp-history-state-body");
    body.set_wrap(true);
    body.set_justify(gtk::Justification::Center);
    body.set_max_width_chars(42);
    card.append(&body);
    card
}

fn icon_text_button(icon_name: &str, text: &str) -> gtk::Button {
    let button = gtk::Button::new();
    button.set_has_frame(false);
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(15);
    content.append(&icon);
    content.append(&gtk::Label::new(Some(text)));
    button.set_child(Some(&content));
    button
}

fn replace_box_child(container: &gtk::Box, child: &impl IsA<gtk::Widget>) {
    clear_box(container);
    container.append(child);
}

fn clear_box(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

fn local_datetime(unix: i64) -> Option<LocalDateTime> {
    let datetime = glib::DateTime::from_unix_local(unix).ok()?;
    Some(LocalDateTime::new(
        datetime.year(),
        datetime.month() as u32,
        datetime.day_of_month() as u32,
        datetime.hour() as u32,
        datetime.minute() as u32,
    ))
}

fn fallback_local_datetime() -> LocalDateTime {
    local_datetime(unix_now()).unwrap_or_else(|| LocalDateTime::new(1970, 1, 1, 0, 0))
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

// FlowBox gives both columns equal tracks. This widget keeps the canonical asymmetric wide
// allocation while still reporting height-for-width stacking for narrow windows.
mod welcome_action_row {
    use super::*;
    use gtk::subclass::prelude::*;
    use gtk::{graphene, gsk};

    #[derive(Default)]
    pub(super) struct WelcomeActionRow {
        pub(super) action: RefCell<Option<gtk::Widget>>,
        pub(super) drop_target: RefCell<Option<gtk::Widget>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WelcomeActionRow {
        const NAME: &'static str = "OkpWelcomeActionRow";
        type Type = super::WelcomeActionRow;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for WelcomeActionRow {
        fn dispose(&self) {
            for child in [self.action.take(), self.drop_target.take()]
                .into_iter()
                .flatten()
            {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for WelcomeActionRow {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let action = self.action.borrow();
            let drop_target = self.drop_target.borrow();
            let Some(action) = action.as_ref() else {
                return (0, 0, -1, -1);
            };
            let Some(drop_target) = drop_target.as_ref() else {
                return (0, 0, -1, -1);
            };

            match orientation {
                gtk::Orientation::Horizontal => {
                    let (action_min, _, _, _) = action.measure(orientation, -1);
                    let (drop_min, _, _, _) = drop_target.measure(orientation, -1);
                    (action_min.max(drop_min), WELCOME_CONTENT_WIDTH, -1, -1)
                }
                gtk::Orientation::Vertical => {
                    let height = if for_size < 0 || !welcome_action_row_stacks(for_size) {
                        WELCOME_ACTION_ROW_HEIGHT
                    } else {
                        2 * WELCOME_ACTION_ROW_HEIGHT + WELCOME_ACTION_GAP
                    };
                    (height, height, -1, -1)
                }
                _ => unreachable!(),
            }
        }

        fn size_allocate(&self, width: i32, _height: i32, baseline: i32) {
            let action = self.action.borrow();
            let drop_target = self.drop_target.borrow();
            let (Some(action), Some(drop_target)) = (action.as_ref(), drop_target.as_ref()) else {
                return;
            };

            action.allocate(
                WELCOME_ACTION_COLUMN_WIDTH.min(width),
                WELCOME_ACTION_ROW_HEIGHT,
                baseline,
                None,
            );
            let (drop_width, drop_y) = if welcome_action_row_stacks(width) {
                (width, WELCOME_ACTION_ROW_HEIGHT + WELCOME_ACTION_GAP)
            } else {
                (width - WELCOME_ACTION_COLUMN_WIDTH - WELCOME_ACTION_GAP, 0)
            };
            let transform = gsk::Transform::new().translate(&graphene::Point::new(
                if drop_y == 0 {
                    (WELCOME_ACTION_COLUMN_WIDTH + WELCOME_ACTION_GAP) as f32
                } else {
                    0.0
                },
                drop_y as f32,
            ));
            drop_target.allocate(
                drop_width,
                WELCOME_ACTION_ROW_HEIGHT,
                baseline,
                Some(transform),
            );
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            for child in [
                self.action.borrow().clone(),
                self.drop_target.borrow().clone(),
            ]
            .into_iter()
            .flatten()
            {
                widget.snapshot_child(&child, snapshot);
            }
        }
    }
}

glib::wrapper! {
    struct WelcomeActionRow(ObjectSubclass<welcome_action_row::WelcomeActionRow>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl WelcomeActionRow {
    #[allow(dead_code)]
    fn new(action: &impl IsA<gtk::Widget>, drop_target: &impl IsA<gtk::Widget>) -> Self {
        use gtk::subclass::prelude::ObjectSubclassIsExt;

        let row: Self = glib::Object::builder().build();
        let imp = row.imp();
        let action = action.clone().upcast::<gtk::Widget>();
        let drop_target = drop_target.clone().upcast::<gtk::Widget>();
        action.set_parent(&row);
        drop_target.set_parent(&row);
        imp.action.replace(Some(action));
        imp.drop_target.replace(Some(drop_target));
        row
    }
}

// GtkScrolledWindow otherwise gives a centered child only its compact natural width. This
// wrapper reports the canonical desktop width while allocating the page down to the viewport
// on narrow windows, preserving the same 26px inner gutter at every supported size.
mod history_page {
    use super::*;
    use gtk::subclass::prelude::*;
    use gtk::{graphene, gsk};

    #[derive(Default)]
    pub(super) struct HistoryPage {
        pub(super) child: RefCell<Option<gtk::Widget>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HistoryPage {
        const NAME: &'static str = "OkpHistoryPage";
        type Type = super::HistoryPage;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for HistoryPage {
        fn dispose(&self) {
            if let Some(child) = self.child.take() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for HistoryPage {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let child = self.child.borrow();
            let Some(child) = child.as_ref() else {
                return (0, 0, -1, -1);
            };

            match orientation {
                gtk::Orientation::Horizontal => (0, HISTORY_WRAPPER_WIDTH, -1, -1),
                gtk::Orientation::Vertical => child.measure(
                    orientation,
                    history_page_width(if for_size < 0 {
                        HISTORY_WRAPPER_WIDTH
                    } else {
                        for_size
                    }),
                ),
                _ => unreachable!(),
            }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let child = self.child.borrow();
            let Some(child) = child.as_ref() else {
                return;
            };
            let child_width = history_page_width(width);
            let transform = gsk::Transform::new().translate(&graphene::Point::new(
                ((width - child_width) / 2) as f32,
                0.0,
            ));
            child.allocate(child_width, height, baseline, Some(transform));
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some(child) = self.child.borrow().as_ref() {
                self.obj().snapshot_child(child, snapshot);
            }
        }
    }
}

glib::wrapper! {
    struct HistoryPage(ObjectSubclass<history_page::HistoryPage>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl HistoryPage {
    fn new(child: &impl IsA<gtk::Widget>) -> Self {
        use gtk::subclass::prelude::ObjectSubclassIsExt;

        let page: Self = glib::Object::builder().build();
        let child = child.clone().upcast::<gtk::Widget>();
        child.set_parent(&page);
        page.imp().child.replace(Some(child));
        page
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn history_icon_stays_square_in_a_tall_viewport() {
        crate::tests::on_gtk_thread(|| {
            let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let card = history_empty_state(false);
            card.add_css_class("is-roomy");
            page.append(&card);
            let tile = card.first_child().expect("empty history graphic");
            for height in [480, 1000] {
                page.allocate(900, height, -1, None);
                assert!(tile.width() >= 54);
                assert_eq!(tile.width(), tile.height());
            }
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn home_poster_keeps_the_history_shelf_in_place() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("frame.png");
            let pixels =
                gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 640, 360)
                    .unwrap();
            pixels.fill(0x4488aaff);
            pixels.savev(&path, "png", &[]).unwrap();
            let window = gtk::ApplicationWindow::builder().build();
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let toast = Rc::new(StatusToast::new());
            let surface = build_empty_surface(&window, state.clone(), toast.clone());
            for (width, height, narrow) in [(1716, 408, false), (960, 276, true)] {
                let measure = |poster_path| {
                    let mut item = crate::tests::recents_fixture_item("Episode", "Videos");
                    item.poster_path = poster_path;
                    let hero = home_hero_card(
                        &item,
                        height,
                        narrow,
                        &gtk::Button::new(),
                        surface.clone(),
                        state.clone(),
                        toast.clone(),
                    );
                    hero.measure(gtk::Orientation::Vertical, width).1
                };
                let placeholder = measure(None);
                assert_eq!(placeholder, height);
                assert_eq!(
                    measure(Some(path.to_string_lossy().into_owned())),
                    placeholder
                );
            }
        });
    }

    #[test]
    fn gtk_continue_watching_geometry_matches_the_design_artifact() {
        let shelf_width = 3 * RECENT_CARD_WIDTH + HISTORY_COLUMN_WIDTH + 3 * RECENT_GAP;

        assert_eq!(WELCOME_CONTENT_WIDTH, 680);
        assert_eq!(shelf_width, 672);
        assert_eq!(WELCOME_SHELF_TRAILING_SPACE, 8);
        assert_eq!(RECENT_CARD_HEIGHT, 110);
        assert_eq!(RECENT_SHELF_ROW_HEIGHT, 148);
        assert_eq!(HISTORY_BUTTON_INSET, 6);
        assert_eq!(WELCOME_ACTION_COLUMN_WIDTH, 132);
        assert_eq!(WELCOME_DROP_TARGET_WIDTH, 534);
        assert_eq!(WELCOME_ACTION_ROW_HEIGHT, 84);
        assert!(!welcome_action_row_stacks(680));
        assert!(welcome_action_row_stacks(679));
        assert!(welcome_action_row_stacks(416));
    }

    #[test]
    fn humanizes_jellyfin_temp_and_user_folders_and_aligns_grid_columns() {
        assert_eq!(
            humanize_location("okpjellyfin://abc/movie.mkv", "media.example.org"),
            "Jellyfin"
        );
        assert_eq!(humanize_location("/var/tmp/demo.mp4", "var › tmp"), "Temp");
        assert_eq!(
            humanize_location("/home/u/Downloads/a.mp4", "u › Downloads"),
            "Downloads"
        );
        assert_eq!(
            humanize_location("https://www.youtube.com/watch?v=1", "youtube.com"),
            "YouTube"
        );
        assert_eq!(compute_grid_columns(900, HOME_CARD_WIDTH, 16, 6), 3);
        assert_eq!(compute_grid_columns(1200, HOME_CARD_WIDTH, 16, 6), 5);
        assert_eq!(compute_grid_columns(200, HOME_CARD_WIDTH, 16, 6), 1);
    }

    #[test]
    fn gtk_history_geometry_uses_the_desktop_canvas_and_shrinks_to_the_viewport() {
        assert_eq!(history_page_width(1600), HISTORY_WRAPPER_WIDTH);
        assert_eq!(history_page_width(1120), 1120);
        assert_eq!(history_page_width(792), 792);
        assert_eq!(history_page_width(480), 480);
        assert_eq!(HISTORY_ROW_MIN_HEIGHT, 60);
        assert_eq!(HISTORY_METADATA_WIDTH, 104);
    }
}
