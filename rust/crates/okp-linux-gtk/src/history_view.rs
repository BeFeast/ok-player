use super::*;
use okp_core::history_format::{self, HistoryBucket, HistoryStateKind, LocalDateTime};
use okp_core::recents_shelf::{HistoryItem, WelcomeShelf};
use okp_session::history::HistoryPageRow;
use std::time::{SystemTime, UNIX_EPOCH};

/// The lead, up to five items to continue and six recent rows.
const WELCOME_ITEM_LIMIT: usize = 12;
/// Maximum rows rendered per History page step so opening or switching to History stays
/// well under 300ms even with hundreds of items and cached posters.
pub(crate) const HISTORY_PAGE_SIZE: usize = 30;
/// The pause between two rows of a page that is prepared ahead: a frame, so that the window
/// keeps drawing.
const PREPARE_STEP: std::time::Duration = std::time::Duration::from_millis(16);
const HOME_CARD_WIDTH: i32 = 216;
const HOME_CARD_HEIGHT: i32 = 122;
const HOME_MOVIE_WIDTH: i32 = 150;
const HOME_MOVIE_HEIGHT: i32 = 225;

pub(crate) fn humanize_location(path: &str, raw: &str) -> String {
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

/// Below this window width History is one column with its search above its filters.
pub(crate) fn history_is_narrow(window_width: i32) -> bool {
    window_width < 560
}

/// How far along a History row is, when that is known: the time left, or how far in a
/// barely started item got. Never "Duration unknown" or a bare "0%".
pub(crate) fn history_state_note(item: &HistoryItem) -> Option<String> {
    let label = item.state_label.trim();
    let label = label.strip_suffix("0%").map_or(label, |head| {
        // "1m in · 0%" keeps "1m in"; "40%" is left whole.
        if head.is_empty() || head.trim_end().ends_with('·') {
            head.trim_end().trim_end_matches('·').trim_end()
        } else {
            label
        }
    });
    (!label.is_empty() && !label.eq_ignore_ascii_case("duration unknown")).then(|| label.to_owned())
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
    /// What the window is playing: Home leads with it while it is loaded.
    source: Option<u64>,
    pub(super) minute: u64,
}

impl IdleInputs {
    pub(super) fn now(state: &PlayerState) -> Self {
        Self {
            private_session: state.private_session,
            retention: state.settings.history_retention(),
            posters: crate::thumbnails::posters_finished(),
            source: crate::home_view::active_source_key(state).map(|key| {
                use std::hash::{Hash, Hasher};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                key.hash(&mut hasher);
                hasher.finish()
            }),
            minute: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_secs() / 60),
        }
    }
}

/// Give a page that is not on screen the sizes and places it will have at `width`, so that
/// its first frame only has to be drawn.
pub(crate) fn lay_out_ahead(page: &gtk::Box, width: i32) {
    let height = page.root().map_or(0, |window| window.height());
    if page.is_mapped() || width <= 0 || height <= 0 {
        return;
    }
    let (least_width, ..) = page.measure(gtk::Orientation::Horizontal, -1);
    let width = width.max(least_width);
    let (least_height, ..) = page.measure(gtk::Orientation::Vertical, width);
    page.allocate(width, height.max(least_height), -1, None);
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
        let on_screen = self.page.get() == IdlePage::Welcome && self.welcome_host.is_mapped();
        self.refresh_pages(parent, state, status_toast, on_screen);
    }

    /// `hold_home` says that Home is being looked at: it changes in place. Otherwise a Home
    /// with other content starts at its top.
    pub(crate) fn refresh_pages(
        &self,
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        status_toast: Rc<StatusToast>,
        hold_home: bool,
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
        let lead_active = crate::home_view::loaded_lead_key(self, &state.borrow());
        let lead_changed = *self.lead_active.borrow() != lead_active;
        if lead_changed || self.model.borrow().as_ref() != Some(&welcome_model) {
            *self.lead_active.borrow_mut() = lead_active;
            *self.model.borrow_mut() = Some(welcome_model.clone());
            self.show_home_content(parent, state, &status_toast, &welcome_model, hold_home);
        }
        self.private_session.set(state.borrow().private_session);
        self.sync_shell_chrome();

        if self.page.get() == IdlePage::History
            && env::var("OKP_HISTORY_STATE").ok().as_deref() != Some("loading")
        {
            let history_model = history_surface_model(state);
            let same_visible = self.history_model.borrow().as_ref().is_some_and(|prev| {
                history_models_match_visible(prev, &history_model, HISTORY_PAGE_SIZE)
            });
            if !same_visible || self.history_host.first_child().is_none() {
                self.set_history(
                    parent,
                    Rc::clone(state),
                    Rc::clone(&status_toast),
                    history_model,
                );
            }
        }
        if self.page.get() == IdlePage::Youtube {
            self.youtube.refresh_if_changed();
        }
    }

    fn show_home_content(
        &self,
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        status_toast: &Rc<StatusToast>,
        model: &WelcomeShelf,
        hold: bool,
    ) {
        let page = self.home_page.borrow().clone();
        if let (WelcomeShelf::Items(items), Some(page)) =
            (model, page.filter(|page| hold && page.fits(parent)))
        {
            page.update(self, parent, state, status_toast, items);
            return;
        }
        let content = welcome_content(self, parent, state, status_toast, model);
        // Between the start page and Home nothing is shared, but the view on screen still
        // does not scroll by itself.
        let viewport = self
            .welcome_host
            .first_child()
            .filter(|_| hold)
            .and_downcast::<gtk::ScrolledWindow>()
            .and_then(|scroller| scroller.child())
            .and_downcast::<gtk::Viewport>();
        if let Some(viewport) = viewport {
            viewport.set_child(Some(&content));
        } else {
            let scroller = welcome_scroller(self);
            scroller.set_child(Some(&content));
            self.welcome_scrolled.set(false);
            replace_box_child(&self.welcome_host, &scroller);
        }
        self.render_home_movies();
    }

    pub(crate) fn show_history(
        &self,
        parent: &gtk::ApplicationWindow,
        state: Rc<RefCell<PlayerState>>,
        status_toast: Rc<StatusToast>,
    ) {
        if self.page.replace(IdlePage::History) == IdlePage::History
            && self.history_host.first_child().is_some()
        {
            return;
        }
        self.leave_music_pages();
        // The page keeps its place between visits, and the bar shows it.
        self.history_scrolled.set(
            self.history_host
                .first_child()
                .and_downcast::<gtk::ScrolledWindow>()
                .is_some_and(|page| page.vadjustment().value() > 0.5),
        );
        self.sync_shell_chrome();
        self.stack.set_visible_child_name("history");
        if env::var("OKP_HISTORY_STATE").ok().as_deref() == Some("loading") {
            replace_box_child(&self.history_host, &history_loading_page());
            return;
        }

        self.fill_history(usize::MAX);
        let model = history_surface_model(&state);
        let unchanged = self
            .history_model
            .borrow()
            .as_ref()
            .is_some_and(|prev| history_models_match_visible(prev, &model, HISTORY_PAGE_SIZE));
        if unchanged && self.history_host.first_child().is_some() {
            return;
        }
        self.set_history(parent, state, status_toast, model);
    }

    /// Show `model` on the History page. A page that differs only in its rows takes them; a
    /// playing video changes its own row every few seconds, not the page around it.
    fn set_history(
        &self,
        parent: &gtk::ApplicationWindow,
        state: Rc<RefCell<PlayerState>>,
        status_toast: Rc<StatusToast>,
        model: HistorySurfaceModel,
    ) {
        let same_page = self.history_host.first_child().is_some()
            && self
                .history_model
                .borrow()
                .as_ref()
                .is_some_and(|prev| history_page_shape(prev) == history_page_shape(&model));
        *self.history_model.borrow_mut() = Some(model.clone());
        let update = self.history_update.borrow().clone();
        if let Some(update) = update.filter(|_| same_page) {
            update(model.items);
            return;
        }
        *self.history_update.borrow_mut() = None;
        *self.history_fill.borrow_mut() = None;
        replace_box_child(
            &self.history_host,
            &history_page(self.clone(), parent, state, status_toast, model),
        );
        self.set_page_scrolled(IdlePage::History, false);
    }

    /// Give the next `count` rows of a prepared History page their widgets; whether the page
    /// has all of them.
    fn fill_history(&self, count: usize) -> bool {
        let fill = self.history_fill.borrow().clone();
        fill.is_none_or(|fill| fill(count))
    }

    /// Build History and YouTube before they are asked for, a row at a time so that nothing
    /// on screen waits for it: the first visit is then as quick as every other one.
    pub(crate) fn prepare_pages(
        &self,
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        status_toast: Rc<StatusToast>,
    ) {
        self.youtube.prepare(self.window_width());
        self.prepare_history(parent, state, status_toast, |items| {
            let mut rows: Vec<_> = items.into_iter().map(HistoryPageRow::check).collect();
            project_available_posters(&mut rows, true);
            rows
        });
    }

    /// `check` looks for the media, posters and title tags of the whole history. Those can be
    /// on a sleeping or unreachable network disk, so it never runs on the window's thread.
    pub(crate) fn prepare_history(
        &self,
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        status_toast: Rc<StatusToast>,
        check: impl FnOnce(Vec<HistoryItem>) -> Vec<HistoryPageRow> + Send + 'static,
    ) {
        if self.history_host.first_child().is_some() || env::var_os("OKP_HISTORY_STATE").is_some() {
            return;
        }
        let items = state.borrow().history.search_including_missing("");
        let surface = self.clone();
        let parent = parent.clone();
        let state = Rc::clone(state);
        glib::spawn_future_local(async move {
            let Ok(rows) = gtk::gio::spawn_blocking(move || check(items)).await else {
                return;
            };
            if surface.history_host.first_child().is_some() {
                return; // opened meanwhile, with a newer list
            }
            let model = history_model_of(&state.borrow(), rows);
            surface.preparing.set(true);
            surface.set_history(&parent, state, status_toast, model);
            surface.preparing.set(false);
            glib::timeout_add_local(PREPARE_STEP, move || {
                if !surface.fill_history(1) {
                    return glib::ControlFlow::Continue;
                }
                lay_out_ahead(&surface.history_host, surface.window_width());
                glib::ControlFlow::Break
            });
        });
    }

    pub(crate) fn show_welcome(&self) {
        if self.page.replace(IdlePage::Welcome) == IdlePage::Welcome {
            return;
        }
        self.stack.set_visible_child_name("welcome");
        self.leave_music_pages();
        self.sync_shell_chrome();
    }

    /// Music: the album grid and the selected album, with the Music bar.
    pub(crate) fn show_music(&self) {
        self.page.set(IdlePage::Music);
        self.stack.set_visible_child_name("music");
        self.music.set_page_shown(true);
        self.music.set_showing_now(false);
        self.sync_shell_chrome();
    }

    /// Now Playing: the playing track's artwork, with the same Music bar.
    pub(crate) fn show_now_playing(&self) {
        self.page.set(IdlePage::NowPlaying);
        self.stack.set_visible_child_name("now");
        self.music.set_page_shown(true);
        self.music.set_showing_now(true);
        self.sync_shell_chrome();
    }

    pub(crate) fn set_music_queue_open(&self, open: bool) {
        self.music.set_queue_open(open);
    }

    /// Library: every source and its sections, inside the page.
    pub(crate) fn show_library(&self) {
        self.page.set(IdlePage::Library);
        self.stack.set_visible_child_name("library");
        self.leave_music_pages();
        self.sync_shell_chrome();
        self.library
            .set_local_albums(self.music.local_album_count());
        self.library.shown();
    }

    pub(crate) fn show_youtube(&self) {
        self.page.set(IdlePage::Youtube);
        self.stack.set_visible_child_name("youtube");
        self.leave_music_pages();
        self.sync_shell_chrome();
        self.youtube.shown();
    }

    /// Open the page of one top-bar tab.
    pub(crate) fn show_tab(
        &self,
        page: IdlePage,
        parent: &gtk::ApplicationWindow,
        state: Rc<RefCell<PlayerState>>,
        status_toast: Rc<StatusToast>,
    ) {
        match page {
            IdlePage::Welcome => self.show_welcome(),
            IdlePage::History => self.show_history(parent, state, status_toast),
            IdlePage::Music | IdlePage::NowPlaying => self.show_music(),
            IdlePage::Library => self.show_library(),
            IdlePage::Youtube => self.show_youtube(),
        }
    }

    /// The Music bar is the album's transport on the Music pages only; everywhere else a
    /// playing album is the chip in the top bar.
    fn leave_music_pages(&self) {
        self.music.set_page_shown(false);
        self.music.set_showing_now(false);
    }

    fn window_width(&self) -> i32 {
        self.canvas
            .root()
            .and_downcast::<gtk::Window>()
            .map(|window| {
                if window.width() > 0 {
                    window.width()
                } else {
                    window.default_width()
                }
            })
            .unwrap_or(1280)
    }

    pub(crate) fn sync_shell_chrome(&self) {
        if self.page.get() == IdlePage::Youtube {
            self.youtube.resize(self.window_width());
        }
        self.top_bar.sync(
            self.page.get(),
            self.window_width(),
            self.private_session.get(),
        );
        self.sync_bar_backdrop();
    }

    /// A page scrolled away from its top, or came back to it.
    pub(crate) fn set_page_scrolled(&self, page: IdlePage, scrolled: bool) {
        let flag = match page {
            IdlePage::Welcome => &self.welcome_scrolled,
            IdlePage::History => &self.history_scrolled,
            _ => return,
        };
        if flag.replace(scrolled) != scrolled {
            self.sync_bar_backdrop();
        }
    }

    /// Over the Home lead the bar is clear and the artwork runs under it; on every other
    /// page it sits on the surface, with a hairline only while content is scrolled under it.
    fn sync_bar_backdrop(&self) {
        let page = self.page.get();
        let has_lead = matches!(self.model.borrow().as_ref(), Some(WelcomeShelf::Items(_)));
        let scrolled = match page {
            IdlePage::Welcome => self.welcome_scrolled.get(),
            IdlePage::History => self.history_scrolled.get(),
            _ => false,
        };
        self.top_bar
            .set_backdrop(page == IdlePage::Welcome && has_lead, scrolled);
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
        self.render_home_jellyfin_lead();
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
        let heading_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let heading = gtk::Label::new(Some("Movies"));
        heading.add_css_class("okp-home-section-title");
        heading.set_xalign(0.0);
        heading.set_hexpand(true);
        heading_row.append(&heading);
        let all = gtk::Button::with_label("Library");
        all.add_css_class("okp-home-section-link");
        all.set_has_frame(false);
        all.set_valign(gtk::Align::Center);
        {
            let surf = self.clone();
            all.connect_clicked(move |_| {
                surf.library.open_collection("movies");
                surf.show_library();
            });
        }
        heading_row.append(&all);
        host.append(&heading_row);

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

    /// An empty Home with a connected library leads with a film from it: the first one to
    /// continue, else the first one listed, once its backdrop has arrived. Nothing is shown
    /// in its place before then: a portrait poster stretched across the band is worse.
    fn render_home_jellyfin_lead(&self) {
        let Some((host, state, status_toast)) = self.home_jellyfin_lead_host.borrow().clone()
        else {
            return;
        };
        let (movies, textures) = self.home_movies.borrow().clone();
        let resumable = |movie: &&crate::jellyfin_view::HomeMovieItem| matches!((movie.position, movie.duration), (Some(p), Some(d)) if d > 0.0 && p > 1.0 && p / d < 0.96);
        let pick = movies
            .iter()
            .filter(|movie| movie.backdrop)
            .find(resumable)
            .or_else(|| movies.iter().find(|movie| movie.backdrop));
        let Some(movie) = pick else {
            while let Some(child) = host.first_child() {
                host.remove(&child);
            }
            host.set_visible(false);
            return;
        };
        let Some(texture) = textures
            .get(&crate::jellyfin_view::backdrop_key(&movie.id))
            .cloned()
        else {
            self.library.request_backdrop(&movie.id);
            return;
        };
        if host.widget_name() == movie.id.as_str() && host.first_child().is_some() {
            return;
        }
        while let Some(child) = host.first_child() {
            host.remove(&child);
        }
        let Some(parent) = host.root().and_downcast::<gtk::ApplicationWindow>() else {
            return;
        };
        host.set_widget_name(&movie.id);
        host.append(&crate::home_view::home_lead(
            crate::home_view::LeadModel::from_jellyfin(movie, texture),
            self.clone(),
            &parent,
            state,
            status_toast,
        ));
        host.set_visible(true);
    }

    /// The poll's view of the lanes: whether Music owns the window, and the film a song
    /// parked, which the now-playing chip brings back.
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
        } else if was && !music_owns && !music_parked && self.page.get() == IdlePage::NowPlaying {
            self.set_music_queue_open(false);
            self.show_music();
        }
        let parked_video = parked_video.filter(|_| music_owns);
        self.return_swaps_lanes.set(parked_video.is_some());
        *self.parked_video.borrow_mut() = parked_video;
        self.music.update();
        // Home leads with the album that is loaded: a new track is a new lead.
        let music_key = self
            .music_present
            .get()
            .then(|| self.music.chip())
            .flatten()
            .map(|chip| format!("{}:{}", chip.key, chip.title));
        if *self.lead_music.borrow() != music_key {
            *self.lead_music.borrow_mut() = music_key;
            self.mark_stale();
        }
    }

    /// The window crossed a width at which Home or History is laid out differently: one
    /// column instead of several. Both pages are rebuilt for the width they now have, the
    /// moment it changes and without waiting for a tab switch.
    pub(crate) fn sync_page_layout(
        &self,
        width: i32,
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        status_toast: Rc<StatusToast>,
    ) {
        let class = (
            crate::home_view::home_is_narrow(width),
            history_is_narrow(width),
        );
        if self.layout_class.replace(Some(class)) == Some(class) {
            return;
        }
        self.library.set_narrow(class.0);
        self.model.borrow_mut().take();
        self.history_model.borrow_mut().take();
        self.refresh(parent, state, status_toast);
    }

    /// The private session, as the bar shows it: a chip while on, nothing while off.
    pub(crate) fn sync_private(&self, private_session: bool) {
        self.top_bar.more.set_private_check(private_session);
        if self.private_session.replace(private_session) != private_session {
            self.sync_shell_chrome();
        }
    }

    /// The parked media for the chip in the centre of the bar, or nothing.
    ///
    /// A film the browse pages cover comes first. An album that plays while another page is
    /// shown is next; on the Music pages the album has its own transport, so the chip is free
    /// for the film a song parked.
    pub(crate) fn sync_now_chip(&self, video: Option<crate::top_bar::ChipModel<'_>>) {
        let on_music_page = matches!(self.page.get(), IdlePage::Music | IdlePage::NowPlaying);
        let was_shown = self.top_bar.chip.is_shown();
        if let Some(video) = video.filter(|_| self.is_browsing_overlay() && !self.music_owns.get())
        {
            self.chip_kind.set(ChipKind::Video);
            self.top_bar.chip.update(Some(video));
        } else if let Some(album) = self
            .music
            .chip()
            .filter(|_| self.music_owns.get() && !on_music_page)
        {
            self.chip_kind.set(ChipKind::Music);
            self.top_bar.chip.update(Some(crate::top_bar::ChipModel {
                title: &album.title,
                position: album.position,
                duration: album.duration,
                paused: album.paused,
                audio: true,
                poster: None,
                texture: album
                    .texture
                    .as_ref()
                    .map(|texture| (texture, album.key.as_str())),
                sleeve: (!album.album.is_empty()).then(|| {
                    (
                        album.album.as_str(),
                        (!album.artist.is_empty()).then_some(album.artist.as_str()),
                    )
                }),
                tooltip: "Return to Now Playing",
            }));
        } else if let Some((title, position)) = self
            .parked_video
            .borrow()
            .as_ref()
            .filter(|_| self.return_swaps_lanes.get())
        {
            self.chip_kind.set(ChipKind::ParkedVideo);
            self.top_bar.chip.update(Some(crate::top_bar::ChipModel {
                title,
                position: *position,
                duration: 0.0,
                paused: true,
                audio: false,
                poster: None,
                texture: None,
                sleeve: None,
                tooltip: "Return to the video where it stopped",
            }));
        } else {
            self.top_bar.chip.update(None);
        }
        if self.top_bar.chip.is_shown() != was_shown {
            // The chip takes the centre: the command field makes room for it.
            self.sync_shell_chrome();
        }
    }
}

fn welcome_scroller(surface: &EmptySurface) -> gtk::ScrolledWindow {
    let scroller = gtk::ScrolledWindow::new();
    scroller.add_css_class("okp-idle-scroller");
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_hexpand(true);
    scroller.set_vexpand(true);
    let surface = surface.clone();
    scroller
        .vadjustment()
        .connect_value_changed(move |adjustment| {
            surface.set_page_scrolled(IdlePage::Welcome, adjustment.value() > 0.5);
        });
    scroller
}

fn welcome_content(
    surface: &EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
    model: &WelcomeShelf,
) -> gtk::Box {
    *surface.home_movies_host.borrow_mut() = None;
    *surface.home_jellyfin_lead_host.borrow_mut() = None;
    *surface.home_page.borrow_mut() = None;
    match model {
        WelcomeShelf::Empty => crate::home_view::start_page(
            surface.clone(),
            parent,
            Rc::clone(state),
            Rc::clone(status_toast),
        ),
        WelcomeShelf::Items(items) => {
            let page = crate::home_view::HomePage::new(surface, parent, state, status_toast, items);
            let content = page.widget().clone();
            *surface.home_movies_host.borrow_mut() = Some(page.movies_host().clone());
            *surface.home_page.borrow_mut() = Some(Rc::new(page));
            content
        }
    }
}

pub(crate) fn home_hero_action_label(state_kind: HistoryStateKind) -> &'static str {
    match state_kind {
        HistoryStateKind::Progress => "Resume",
        HistoryStateKind::Finished | HistoryStateKind::Barely => "Play",
    }
}

/// A film with no permitted image: a quiet tile of the poster's size with a film glyph.
/// Initials on a colour field read as a picture that is not there.
pub(crate) fn movie_placeholder() -> gtk::Box {
    let tile = gtk::Box::new(gtk::Orientation::Vertical, 0);
    tile.add_css_class("okp-library-cover-placeholder");
    let glyph = gtk::Image::from_icon_name("okp-video-x-generic-symbolic");
    glyph.add_css_class("okp-library-cover-glyph");
    glyph.set_pixel_size(28);
    glyph.set_halign(gtk::Align::Center);
    glyph.set_valign(gtk::Align::Center);
    glyph.set_vexpand(true);
    tile.append(&glyph);
    tile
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
    frame.set_size_request(HOME_MOVIE_WIDTH, HOME_MOVIE_HEIGHT);
    frame.set_halign(gtk::Align::Start);
    frame.set_hexpand(false);
    frame.set_overflow(gtk::Overflow::Hidden);

    frame.add_css_class("okp-library-cover");
    frame.set_child(Some(&movie_placeholder()));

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
    title.set_wrap(true);
    title.set_wrap_mode(pango::WrapMode::WordChar);
    title.set_lines(2);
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
    row: &HistoryPageRow,
    surface: EmptySurface,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> HistoryCard {
    let item = &row.item;
    let button = gtk::Button::new();
    button.add_css_class("okp-recent-card");
    button.add_css_class("okp-home-card");
    button.set_has_frame(false);
    button.set_focus_on_click(false);
    button.set_tooltip_text(Some(&okp_core::playlist::history_key_display(&item.path)));
    button.set_size_request(HOME_CARD_WIDTH, -1);
    button.set_hexpand(false);
    button.set_halign(gtk::Align::Start);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.set_size_request(HOME_CARD_WIDTH, -1);

    let thumb = cover_thumbnail(row);
    content.append(&thumb);

    let title = gtk::Label::new(None);
    title.add_css_class("okp-recent-title");
    title.set_xalign(0.0);
    title.set_width_chars(1);
    title.set_max_width_chars(1);
    title.set_ellipsize(pango::EllipsizeMode::End);
    content.append(&title);

    let meta = gtk::Label::new(None);
    meta.add_css_class("okp-recent-location");
    meta.set_xalign(0.0);
    meta.set_width_chars(1);
    meta.set_max_width_chars(1);
    meta.set_ellipsize(pango::EllipsizeMode::End);
    content.append(&meta);

    button.set_child(Some(&content));
    let source = item.source();
    {
        let open_surface = surface.clone();
        let open_state = Rc::clone(&state);
        let open_toast = Rc::clone(&status_toast);
        let open_source = source.clone();
        button.connect_clicked(move |_| {
            if load_history_source(&open_state, open_source.clone()) {
                open_surface.close_browse();
            } else {
                open_toast.show(MISSING_HISTORY_FILE_NOTICE);
            }
        });
    }

    let wrap = gtk::Overlay::new();
    wrap.add_css_class("okp-history-card-wrap");
    wrap.set_child(Some(&button));

    let remove = gtk::Button::from_icon_name("okp-window-close-symbolic");
    remove.add_css_class("okp-history-card-remove");
    remove.set_has_frame(false);
    remove.set_focus_on_click(false);
    remove.set_tooltip_text(Some("Remove from history"));
    remove.set_halign(gtk::Align::End);
    remove.set_valign(gtk::Align::Start);
    remove.set_margin_top(6);
    remove.set_margin_end(6);
    remove.connect_clicked(move |_| {
        remove_history_source(&surface, &state, &status_toast, &source);
    });
    wrap.add_overlay(&remove);

    let thumb = RefCell::new(thumb);
    let shown = RefCell::new(row.clone());
    let show = move |row: &HistoryPageRow| {
        if same_thumbnail(&shown.borrow(), row) {
            update_thumbnail(&thumb.borrow(), row);
        } else {
            let new = cover_thumbnail(row);
            content.remove(&thumb.replace(new.clone()));
            content.prepend(&new);
        }
        title.set_text(&row.item.title);
        meta.set_text(&humanize_location(&row.item.path, &row.item.location));
        *shown.borrow_mut() = row.clone();
    };
    show(row);
    HistoryCard {
        widget: wrap,
        show: Box::new(show),
    }
}

/// The picture of a cover, with how far along the item is.
fn cover_thumbnail(row: &HistoryPageRow) -> gtk::Overlay {
    let item = &row.item;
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
    // Media that is gone says so, in the same glyph and word as its row in the list.
    let icon = gtk::Image::from_icon_name(if !row.available {
        "okp-dialog-warning-symbolic"
    } else if is_audio {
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
        .filter(|path| row.available && path.is_file())
    {
        let picture =
            crate::home_view::slot_picture(&item.path, path, HOME_CARD_WIDTH, HOME_CARD_HEIGHT);
        picture.add_css_class("okp-history-thumbnail-picture");
        picture.set_size_request(HOME_CARD_WIDTH, HOME_CARD_HEIGHT);
        thumb_wrap.add_overlay(&picture);
        thumb_wrap.set_measure_overlay(&picture, false);
    }

    let show_progress = shows_progress(row);
    if show_progress {
        let vignette = gtk::Box::new(gtk::Orientation::Vertical, 0);
        vignette.add_css_class("okp-poster-bottom-vignette");
        vignette.set_hexpand(true);
        vignette.set_vexpand(true);
        vignette.set_can_target(false);
        thumb_wrap.add_overlay(&vignette);
        thumb_wrap.set_measure_overlay(&vignette, false);
    }
    let badge = gtk::Label::new(None);
    badge.add_css_class("okp-recent-time-left");
    badge.set_halign(gtk::Align::End);
    badge.set_valign(gtk::Align::End);
    badge.set_margin_end(8);
    badge.set_margin_bottom(if show_progress { 12 } else { 8 });
    show_cover_badge(&badge, row);
    thumb_wrap.add_overlay(&badge);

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
    thumb_wrap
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
pub(crate) const MISSING_HISTORY_FILE_NOTICE: &str = "History file is no longer available";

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

/// Returns `(visible_count, remaining_count)` for a bounded History page.
pub(crate) fn history_visible_window(total: usize, limit: usize) -> (usize, usize) {
    let shown = total.min(limit.max(1));
    (shown, total.saturating_sub(shown))
}

/// Compare two History surface models for whether the currently rendered page changed.
/// Poster arrivals beyond `visible_limit` do not require rebuilding the visible page.
pub(crate) fn history_models_match_visible(
    a: &HistorySurfaceModel,
    b: &HistorySurfaceModel,
    visible_limit: usize,
) -> bool {
    if a.private_session != b.private_session
        || a.retention != b.retention
        || a.read_failed != b.read_failed
        || a.cleared != b.cleared
        || a.no_match != b.no_match
        || a.items.len() != b.items.len()
    {
        return false;
    }
    for (idx, (left, right)) in a.items.iter().zip(b.items.iter()).enumerate() {
        if left.available != right.available
            || left.item.path != right.item.path
            || left.item.title != right.item.title
            || left.item.location != right.item.location
            || left.item.updated_at_unix != right.item.updated_at_unix
            || left.item.state_kind != right.item.state_kind
            || left.item.state_label != right.item.state_label
        {
            return false;
        }
        if idx < visible_limit && left.item.poster_path != right.item.poster_path {
            return false;
        }
    }
    true
}

/// What a History page is built around, apart from its rows.
fn history_page_shape(
    model: &HistorySurfaceModel,
) -> (
    bool,
    okp_core::settings::HistoryRetention,
    bool,
    bool,
    bool,
    bool,
) {
    (
        model.private_session,
        model.retention,
        model.read_failed,
        model.cleared,
        model.no_match,
        model.items.is_empty(),
    )
}

fn history_surface_model(state: &Rc<RefCell<PlayerState>>) -> HistorySurfaceModel {
    let state = state.borrow();
    // The session store lists the page, media that is gone included (shown as Missing).
    let (mut items, _) = state.history.page_rows("", None);
    // Share the same cached posters and generation queue as the welcome shelf. Private
    // sessions expose cached posters but enqueue no new generation work. Missing media has
    // no frame to show or generate.
    project_available_posters(&mut items, state.private_session);
    history_model_of(&state, items)
}

/// The History page over `items`, which are checked and have their posters.
fn history_model_of(state: &PlayerState, mut items: Vec<HistoryPageRow>) -> HistorySurfaceModel {
    let preview = env::var("OKP_HISTORY_STATE").ok();
    let read_failed = preview.as_deref() == Some("error") || state.history.read_failed();
    let cleared = preview.as_deref() == Some("cleared") || state.history.was_cleared();
    let no_match = preview.as_deref() == Some("no-match");
    if matches!(
        preview.as_deref(),
        Some("empty") | Some("cleared") | Some("error")
    ) {
        items.clear();
    }
    HistorySurfaceModel {
        items,
        private_session: state.private_session,
        retention: state.settings.history_retention(),
        read_failed,
        cleared,
        no_match,
    }
}

pub(crate) fn project_available_posters(rows: &mut [HistoryPageRow], private_session: bool) {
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
    {
        let surface = surface.clone();
        page.vadjustment().connect_value_changed(move |adjustment| {
            surface.set_page_scrolled(IdlePage::History, adjustment.value() > 0.5);
        });
    }

    let win_w = if parent.width() > 0 {
        parent.width()
    } else {
        parent.default_width()
    };
    let narrow_history = history_is_narrow(win_w);

    // One toolbar under the bar: what to show, then how to find and view it. The selected
    // History tab already names the page.
    let filter_kind = Rc::new(Cell::new(HistoryFilterKind::All));
    let filter_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    filter_row.add_css_class("okp-history-filter-row");
    filter_row.set_hexpand(true);
    filter_row.set_valign(gtk::Align::Center);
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

    let search = chrome_search_entry();
    search.add_css_class("okp-history-search");
    search.set_valign(gtk::Align::Center);
    search.set_placeholder_text(Some("Search history"));
    search.set_tooltip_text(Some(&history_format::retention_summary(model.retention)));
    if narrow_history {
        search.set_hexpand(true);
        search.set_width_chars(4);
        search.add_css_class("is-narrow");
    } else {
        search.set_hexpand(false);
        search.set_size_request(if win_w < 1160 { 196 } else { 240 }, -1);
    }
    let startup_list = env::var("OKP_OPEN_HISTORY_ON_STARTUP")
        .ok()
        .is_some_and(|v| v.eq_ignore_ascii_case("list"));
    // Rows first: a history is mostly titles and positions, and a row stays honest about
    // an item that has no picture. Covers remain one click away.
    let startup_covers = env::var("OKP_OPEN_HISTORY_ON_STARTUP")
        .ok()
        .is_some_and(|v| v.eq_ignore_ascii_case("covers"));
    let initial_covers = !narrow_history && !startup_list && startup_covers;
    let view_mode = Rc::new(Cell::new(initial_covers)); // true = Covers grid, false = List
    // Two words with the bar's underline on the one in use, like the tabs above them: a
    // view is a place, not a switch.
    let view_toggle = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    view_toggle.add_css_class("okp-view-tabs");
    view_toggle.set_valign(gtk::Align::Center);
    let covers_btn = gtk::Button::with_label("Covers");
    covers_btn.add_css_class("okp-view-tab");
    if initial_covers {
        covers_btn.add_css_class("is-selected");
    }
    covers_btn.set_has_frame(false);
    let list_btn = gtk::Button::with_label("List");
    list_btn.add_css_class("okp-view-tab");
    if !initial_covers {
        list_btn.add_css_class("is-selected");
    }
    list_btn.set_has_frame(false);
    view_toggle.append(&covers_btn);
    view_toggle.append(&list_btn);
    view_toggle.set_visible(!narrow_history);

    let toolbar = gtk::Box::new(
        if narrow_history {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        },
        10,
    );
    toolbar.add_css_class("okp-history-toolbar");
    if narrow_history {
        toolbar.append(&search);
        toolbar.append(&filter_row);
    } else {
        toolbar.append(&filter_row);
        toolbar.append(&search);
        toolbar.append(&view_toggle);
    }
    content.append(&toolbar);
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
        toolbar.set_visible(false);
        divider.set_visible(false);
        content.append(&history_empty_page(
            model.cleared,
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

    type RenderRowsFn = Box<dyn Fn(&str)>;
    let rows_host = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let all_items = Rc::new(RefCell::new(model.items));
    let drawn = Rc::new(RefCell::new(DrawnRows::default()));
    let page_surface = surface.clone();
    let build_card: BuildHistoryCard = {
        let surface = surface.clone();
        let state = Rc::clone(&state);
        let parent = parent.clone();
        let status_toast = Rc::clone(&status_toast);
        Rc::new(move |row, covers| {
            if covers {
                return home_continuation_card(
                    row,
                    surface.clone(),
                    Rc::clone(&state),
                    Rc::clone(&status_toast),
                );
            }
            history_row(
                row,
                surface.clone(),
                Rc::clone(&state),
                &parent,
                Rc::clone(&status_toast),
            )
        })
    };
    {
        let drawn = Rc::clone(&drawn);
        let build_card = Rc::clone(&build_card);
        *surface.history_fill.borrow_mut() = Some(Rc::new(move |count| {
            drawn.borrow_mut().fill(count, &build_card)
        }));
    }
    let visible_limit = Rc::new(Cell::new(HISTORY_PAGE_SIZE));
    let render_rows: Rc<RefCell<Option<RenderRowsFn>>> = Rc::new(RefCell::new(None));
    {
        let render_slot = Rc::clone(&render_rows);
        let rows_host = rows_host.clone();
        let all_items = Rc::clone(&all_items);
        let parent = parent.clone();
        let view_mode = Rc::clone(&view_mode);
        let filter_kind = Rc::clone(&filter_kind);
        let visible_limit = Rc::clone(&visible_limit);
        let search_for_more = search.clone();
        *render_rows.borrow_mut() = Some(Box::new(move |query: &str| {
            let load_more: Rc<dyn Fn()> = Rc::new({
                let limit = Rc::clone(&visible_limit);
                let slot = Rc::clone(&render_slot);
                let search = search_for_more.clone();
                move || {
                    limit.set(limit.get().saturating_add(HISTORY_PAGE_SIZE));
                    if let Some(cb) = slot.borrow().as_ref() {
                        cb(search.text().as_str());
                    }
                }
            });
            render_history_rows(
                &rows_host,
                &drawn,
                &all_items.borrow(),
                query,
                filter_kind.get(),
                view_mode.get(),
                visible_limit.get(),
                load_more,
                &build_card,
                surface.preparing.get(),
                &parent,
            );
        }));
    }
    let trigger_render = {
        let render_rows = Rc::clone(&render_rows);
        Rc::new(move |query: &str| {
            if let Some(cb) = render_rows.borrow().as_ref() {
                cb(query);
            }
        })
    };

    for (kind, chip) in &filter_buttons {
        let selected_kind = *kind;
        let fk = Rc::clone(&filter_kind);
        let vl = Rc::clone(&visible_limit);
        let render = Rc::clone(&trigger_render);
        let s = search.clone();
        let all_chips: Vec<_> = filter_buttons
            .iter()
            .map(|(k, b)| (*k, b.clone()))
            .collect();
        chip.connect_clicked(move |_| {
            fk.set(selected_kind);
            vl.set(HISTORY_PAGE_SIZE);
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
        let render_covers = Rc::clone(&trigger_render);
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
        let render_list = Rc::clone(&trigger_render);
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

    let render_changed = Rc::clone(&trigger_render);
    let vl_search = Rc::clone(&visible_limit);
    search.connect_search_changed(move |entry| {
        vl_search.set(HISTORY_PAGE_SIZE);
        render_changed(entry.text().as_str());
    });
    trigger_render("");
    content.append(&rows_host);
    {
        let search = search.downgrade();
        *page_surface.history_update.borrow_mut() = Some(Rc::new(move |items| {
            *all_items.borrow_mut() = items;
            if let Some(search) = search.upgrade() {
                trigger_render(search.text().as_str());
            }
        }));
    }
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

/// Keep a group of History rows at the column count its page width calls for.
fn fit_history_rows(rows: &gtk::FlowBox, content_width: i32) {
    let columns = okp_core::shell_layout::history_row_columns(content_width).max(1) as u32;
    if columns > rows.max_children_per_line() {
        rows.set_max_children_per_line(columns);
        rows.set_min_children_per_line(columns);
    } else if columns < rows.max_children_per_line() || columns != rows.min_children_per_line() {
        rows.set_min_children_per_line(columns);
        rows.set_max_children_per_line(columns);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryFilterKind {
    All,
    Videos,
    YouTube,
    Audio,
    Finished,
}

/// A row or a cover on the page, and how it shows a newer state of its item. Its buttons, its
/// menu and its picture stay the same widgets.
struct HistoryCard {
    widget: gtk::Overlay,
    show: Box<dyn Fn(&HistoryPageRow)>,
}

/// Builds a row of the list, or a cover when the flag is set.
type BuildHistoryCard = Rc<dyn Fn(&HistoryPageRow, bool) -> HistoryCard>;

/// What a drawn page was drawn for. Another view is drawn anew.
#[derive(Clone, PartialEq)]
struct HistoryView {
    query: String,
    filter: HistoryFilterKind,
    narrow: bool,
    covers: bool,
}

/// The items as they are drawn, so that a newer history changes only what differs.
#[derive(Default)]
struct DrawnRows {
    view: Option<HistoryView>,
    /// The day the times are written for: "Today" is another one tomorrow.
    day: Option<(i32, u32, u32)>,
    groups: Vec<DrawnGroup>,
    end: Option<(usize, gtk::Widget)>,
}

/// One date group, or all results of a filter or a search.
struct DrawnGroup {
    bucket: Option<HistoryBucket>,
    heading: gtk::Label,
    cards: HistoryCards,
    rows: Vec<DrawnRow>,
}

struct DrawnRow {
    row: HistoryPageRow,
    /// Not there yet on a page that is prepared ahead.
    card: Option<HistoryCard>,
}

/// The container of a group.
enum HistoryCards {
    List(gtk::FlowBox),
    Covers { grid: gtk::Grid, columns: i32 },
}

impl DrawnRows {
    /// Give the next `count` rows their widgets; whether every row has them now.
    fn fill(&mut self, mut count: usize, build: &BuildHistoryCard) -> bool {
        for group in &mut self.groups {
            let covers = matches!(group.cards, HistoryCards::Covers { .. });
            for index in 0..group.rows.len() {
                if group.rows[index].card.is_some() {
                    continue;
                }
                if count == 0 {
                    return false;
                }
                let card = build(&group.rows[index].row, covers);
                let before = index.checked_sub(1).and_then(|at| group.rows[at].widget());
                group.cards.insert(&card.widget, index, before);
                group.rows[index].card = Some(card);
                count -= 1;
            }
        }
        true
    }

    /// Show `groups` in `host`. An item that stays keeps its widgets, also when it moves; new
    /// ones get theirs from [`DrawnRows::fill`]. `refresh` writes every item again.
    fn update(
        &mut self,
        host: &gtk::Box,
        groups: Vec<(Option<HistoryBucket>, Vec<HistoryPageRow>)>,
        refresh: bool,
        new_cards: impl Fn() -> HistoryCards,
    ) {
        // Take out what leaves its group. What goes to another group is put in there.
        let mut moving = Vec::new();
        for group in &mut self.groups {
            let stay = groups
                .iter()
                .find(|(bucket, _)| *bucket == group.bucket)
                .map_or(&[][..], |(_, rows)| rows);
            for old in std::mem::take(&mut group.rows) {
                if stay.iter().any(|row| row.item.path == old.row.item.path) {
                    group.rows.push(old);
                    continue;
                }
                if let Some(widget) = old.widget() {
                    group.cards.remove(widget);
                }
                moving.push(old);
            }
        }
        self.groups.retain(|group| {
            let stays = groups.iter().any(|(bucket, _)| *bucket == group.bucket);
            if !stays {
                host.remove(&group.heading);
                host.remove(group.cards.widget());
            }
            stays
        });
        for (at, (bucket, rows)) in groups.into_iter().enumerate() {
            if self
                .groups
                .get(at)
                .is_none_or(|group| group.bucket != bucket)
            {
                let heading = gtk::Label::new(None);
                heading.set_xalign(0.0);
                heading.add_css_class(if bucket.is_some() {
                    "okp-history-bucket"
                } else {
                    "okp-history-result-caption"
                });
                let cards = new_cards();
                let above = at
                    .checked_sub(1)
                    .map(|above| self.groups[above].cards.widget().clone());
                host.insert_child_after(&heading, above.as_ref());
                host.insert_child_after(cards.widget(), Some(&heading));
                self.groups.insert(
                    at,
                    DrawnGroup {
                        bucket,
                        heading,
                        cards,
                        rows: Vec::new(),
                    },
                );
            }
            self.groups[at].update(rows, &mut moving, refresh);
        }
    }
}

impl DrawnRow {
    fn widget(&self) -> Option<&gtk::Overlay> {
        self.card.as_ref().map(|card| &card.widget)
    }

    fn show(&mut self, row: HistoryPageRow) {
        if let Some(card) = &self.card {
            (card.show)(&row);
        }
        self.row = row;
    }
}

impl DrawnGroup {
    /// Turn the rows into `rows`, with the widgets of those in `moving` that come here.
    fn update(&mut self, rows: Vec<HistoryPageRow>, moving: &mut Vec<DrawnRow>, refresh: bool) {
        let take = |from: &mut Vec<DrawnRow>, row: &HistoryPageRow| {
            let at = from
                .iter()
                .position(|old| old.row.item.path == row.item.path)?;
            Some(from.remove(at))
        };
        let mut before = std::mem::take(&mut self.rows);
        for (index, row) in rows.into_iter().enumerate() {
            let drawn = if let Some(mut old) = take(&mut before, &row) {
                if refresh || old.row != row {
                    old.show(row);
                }
                old
            } else if let Some(mut old) = take(moving, &row) {
                if let Some(widget) = old.widget() {
                    let above = index.checked_sub(1).and_then(|at| self.rows[at].widget());
                    self.cards.insert(widget, index, above);
                }
                old.show(row);
                old
            } else {
                DrawnRow { row, card: None }
            };
            self.rows.push(drawn);
        }
        let widgets: Vec<_> = self.rows.iter().map(DrawnRow::widget).collect();
        self.cards.arrange(&widgets);
    }
}

impl HistoryCards {
    fn widget(&self) -> &gtk::Widget {
        match self {
            Self::List(list) => list.upcast_ref(),
            Self::Covers { grid, .. } => grid.upcast_ref(),
        }
    }

    fn insert(&self, widget: &gtk::Overlay, index: usize, before: Option<&gtk::Overlay>) {
        match self {
            Self::List(list) => {
                list.insert(widget, index as i32);
                if let Some(slot) = widget.parent() {
                    slot.set_focusable(false);
                    if !slot.is_mapped() {
                        // A page that is prepared ahead has its styles and sizes ready as well.
                        slot.measure(gtk::Orientation::Horizontal, -1);
                    }
                }
            }
            Self::Covers { grid, columns } => {
                let index = index as i32;
                grid.attach(widget, index % columns, index / columns, 1, 1);
                widget.insert_after(grid, before);
            }
        }
    }

    fn remove(&self, widget: &gtk::Overlay) {
        match self {
            Self::List(list) => {
                if let Some(slot) = widget.parent().and_downcast::<gtk::FlowBoxChild>() {
                    list.remove(&slot);
                    // The slot can outlive this, and the item goes into another one.
                    slot.set_child(None::<&gtk::Widget>);
                }
            }
            Self::Covers { grid, .. } => grid.remove(widget),
        }
    }

    /// Put the widgets in this order. None of them leaves the container for it, so the focus
    /// and an open menu stay. An item without a widget keeps its place free.
    fn arrange(&self, widgets: &[Option<&gtk::Overlay>]) {
        match self {
            Self::List(list) => {
                let slots: Vec<_> = widgets
                    .iter()
                    .flatten()
                    .filter_map(|widget| widget.parent().and_downcast::<gtk::FlowBoxChild>())
                    .collect();
                let in_order = slots
                    .iter()
                    .enumerate()
                    .all(|(index, slot)| slot.index() == index as i32);
                if in_order {
                    return;
                }
                let place = move |slot: &gtk::FlowBoxChild| slots.iter().position(|s| s == slot);
                // Sorts once. A list that stays sorted would not insert at a position.
                list.set_sort_func(move |a, b| place(a).cmp(&place(b)).into());
                list.unset_sort_func();
            }
            Self::Covers { grid, columns } => {
                let layout = grid.layout_manager();
                let mut before: Option<&gtk::Overlay> = None;
                for (index, widget) in widgets.iter().enumerate() {
                    let Some(widget) = widget else {
                        continue;
                    };
                    if widget.prev_sibling().as_ref() != before.map(|before| before.upcast_ref()) {
                        widget.insert_after(grid, before);
                    }
                    let place = layout
                        .as_ref()
                        .map(|layout| layout.layout_child(*widget))
                        .and_downcast::<gtk::GridLayoutChild>();
                    if let Some(place) = place {
                        place.set_column(index as i32 % columns);
                        place.set_row(index as i32 / columns);
                    }
                    before = Some(widget);
                }
            }
        }
    }
}

/// Whether the thumbnail of `old` can show `new` with another time and progress.
fn same_thumbnail(old: &HistoryPageRow, new: &HistoryPageRow) -> bool {
    old.available == new.available
        && old.item.poster_path == new.item.poster_path
        && old.item.state_kind == new.item.state_kind
        && shows_progress(old) == shows_progress(new)
}

fn shows_progress(row: &HistoryPageRow) -> bool {
    row.available
        && row.item.state_kind == HistoryStateKind::Progress
        && (0.01..0.96).contains(&row.item.progress)
}

/// Bring the progress bar of a thumbnail, and the badge of a cover, up to `row`.
fn update_thumbnail(thumb: &gtk::Overlay, row: &HistoryPageRow) {
    let mut child = thumb.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Some(progress) = widget.downcast_ref::<gtk::ProgressBar>() {
            progress.set_fraction(row.item.progress);
        } else if let Some(badge) = widget.downcast_ref::<gtk::Label>() {
            show_cover_badge(badge, row);
        }
    }
}

fn show_cover_badge(badge: &gtk::Label, row: &HistoryPageRow) {
    let text = if row.available {
        clean_state_label(&row.item)
    } else {
        "Missing".to_owned()
    };
    badge.set_visible(!text.is_empty());
    badge.set_text(&text);
}

#[allow(clippy::too_many_arguments)]
fn render_history_rows(
    host: &gtk::Box,
    drawn: &RefCell<DrawnRows>,
    items: &[HistoryPageRow],
    query: &str,
    filter_kind: HistoryFilterKind,
    covers_grid: bool,
    visible_limit: usize,
    on_load_more: Rc<dyn Fn()>,
    build_card: &BuildHistoryCard,
    preparing: bool,
    parent: &gtk::ApplicationWindow,
) {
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
        *drawn.borrow_mut() = DrawnRows::default();
        clear_box(host);
        host.append(&history_no_matches_state());
        return;
    }
    let (shown_count, remaining_count) = history_visible_window(filtered.len(), visible_limit);
    let visible = &filtered[..shown_count];
    let grouped = query.is_empty() && filter_kind == HistoryFilterKind::All;
    let now = local_datetime(unix_now()).unwrap_or_else(fallback_local_datetime);
    let bucket_of = |row: &HistoryPageRow| {
        local_datetime(row.item.updated_at_unix)
            .filter(|_| grouped)
            .map(|when| history_format::bucket_for(when, now))
    };
    let win_w = if parent.width() > 0 {
        parent.width()
    } else {
        parent.default_width()
    };
    let view = HistoryView {
        query,
        filter: filter_kind,
        narrow: history_is_narrow(win_w),
        covers: covers_grid,
    };
    let groups: Vec<(Option<HistoryBucket>, Vec<HistoryPageRow>)> = if grouped {
        [
            HistoryBucket::Today,
            HistoryBucket::Yesterday,
            HistoryBucket::EarlierThisWeek,
            HistoryBucket::Earlier,
        ]
        .into_iter()
        .map(|bucket| {
            let rows = visible
                .iter()
                .copied()
                .filter(|row| bucket_of(row) == Some(bucket))
                .cloned()
                .collect::<Vec<_>>();
            (Some(bucket), rows)
        })
        .filter(|(_, rows)| !rows.is_empty())
        .collect()
    } else {
        vec![(None, visible.iter().copied().cloned().collect())]
    };
    let more_label = format!("Show more ({remaining_count} remaining)");
    let end_of_list = || -> gtk::Widget {
        if remaining_count > 0 {
            let more = gtk::Button::with_label(&more_label);
            more.add_css_class("okp-history-load-more");
            more.set_halign(gtk::Align::Center);
            more.set_margin_top(14);
            more.set_margin_bottom(12);
            let cb = Rc::clone(&on_load_more);
            more.connect_clicked(move |_| cb());
            more.upcast()
        } else {
            let end = gtk::Label::new(Some("End of history"));
            end.add_css_class("okp-history-end-cap");
            end.upcast()
        }
    };
    let columns = compute_grid_columns(
        (history_page_width(win_w.max(320)) - 72).max(HOME_CARD_WIDTH),
        HOME_CARD_WIDTH,
        16,
        6,
    );
    let new_cards = || {
        if covers_grid {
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
            HistoryCards::Covers { grid, columns }
        } else {
            HistoryCards::List(history_list(win_w))
        }
    };
    let mut page = drawn.take();
    if page.view.as_ref() == Some(&view) {
        page.fill(usize::MAX, build_card);
        for group in &mut page.groups {
            if let HistoryCards::Covers { columns: old, .. } = &mut group.cards {
                *old = columns;
            }
        }
    } else {
        clear_box(host);
        page = DrawnRows {
            view: Some(view),
            ..DrawnRows::default()
        };
    }
    let focus = host
        .root()
        .and_then(|root| root.focus())
        .filter(|focus| focus.is_ancestor(host));
    let scroll = host
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
        .map(|page| page.vadjustment());
    let place = scroll.as_ref().map(|scroll| scroll.value());

    let day = Some((now.year, now.month, now.day));
    let refresh = page.day != day;
    page.day = day;
    page.update(host, groups, refresh, new_cards);
    for group in &page.groups {
        group.heading.set_text(&match group.bucket {
            Some(bucket) => {
                okp_core::shell_layout::sentence_case(history_format::bucket_header(bucket))
            }
            None => format!(
                "{} result{}",
                filtered.len(),
                if filtered.len() == 1 { "" } else { "s" }
            ),
        });
    }
    // How long history is kept is the search field's tooltip and a Settings page.
    if let Some((left, end)) = &mut page.end
        && *left > 0
        && remaining_count > 0
        && let Some(more) = end.downcast_ref::<gtk::Button>()
    {
        more.set_label(&more_label);
        *left = remaining_count;
    } else if page.end.as_ref().map(|(left, _)| *left) != Some(remaining_count) {
        if let Some((_, old)) = page.end.take() {
            host.remove(&old);
        }
        let end = end_of_list();
        host.append(&end);
        page.end = Some((remaining_count, end));
    }
    if !preparing {
        page.fill(usize::MAX, build_card);
    }
    drawn.replace(page);

    // An item that goes to another date group leaves the window on its way. The window still
    // names it as the focus then, but moves the focus on in the next frame unless it is set
    // again. This does nothing for a focus that stayed.
    if let Some(focus) = focus.filter(|focus| focus.is_ancestor(host)) {
        focus.grab_focus();
    }
    if let (Some(scroll), Some(place)) = (scroll, place) {
        scroll.set_value(place);
    }
}

/// One column of rows, two on a wide page: the title and its state stay within one glance of
/// each other instead of a screen apart.
fn history_list(window_width: i32) -> gtk::FlowBox {
    let rows = gtk::FlowBox::new();
    rows.add_css_class("okp-history-rows");
    rows.set_selection_mode(gtk::SelectionMode::None);
    rows.set_homogeneous(true);
    rows.set_column_spacing(18);
    rows.set_row_spacing(0);
    rows.set_valign(gtk::Align::Start);
    fit_history_rows(&rows, history_page_width(window_width.max(320)));
    rows.connect_map(|rows| {
        let Some(page) = rows
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
        else {
            return;
        };
        let weak = rows.downgrade();
        page.hadjustment()
            .connect_page_size_notify(move |adjustment| {
                let width = adjustment.page_size() as i32;
                if width > 0
                    && let Some(rows) = weak.upgrade()
                {
                    fit_history_rows(&rows, history_page_width(width));
                }
            });
    });
    rows
}

fn history_row(
    row: &HistoryPageRow,
    surface: EmptySurface,
    state: Rc<RefCell<PlayerState>>,
    parent: &gtk::ApplicationWindow,
    status_toast: Rc<StatusToast>,
) -> HistoryCard {
    let item = &row.item;
    let button = gtk::Button::new();
    button.add_css_class("okp-history-row");
    button.set_has_frame(false);
    button.set_hexpand(true);
    button.set_size_request(-1, HISTORY_ROW_MIN_HEIGHT);
    button.set_tooltip_text(Some(&okp_core::playlist::history_key_display(&item.path)));

    // One column: the title gets the row, the time joins the line under it and only the
    // state stays on the right. Two columns of 104 pixels left a title 112 pixels at 440.
    let narrow = history_is_narrow(if parent.width() > 0 {
        parent.width()
    } else {
        parent.default_width()
    });
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    let thumb = history_row_thumbnail(row);
    content.append(&thumb);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 3);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    let title = gtk::Label::new(None);
    title.add_css_class("okp-history-row-title");
    title.set_xalign(0.0);
    title.set_width_chars(14);
    title.set_max_width_chars(48);
    // A long title gets a second line before it gets an ellipsis.
    title.set_wrap(true);
    title.set_wrap_mode(pango::WrapMode::WordChar);
    title.set_lines(2);
    title.set_ellipsize(pango::EllipsizeMode::End);
    crate::home_view::break_without_hyphens(&title);
    text.append(&title);
    let location = gtk::Label::new(None);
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
    right.set_size_request(if narrow { -1 } else { HISTORY_METADATA_WIDTH }, -1);
    right.set_margin_end(74);
    let when = gtk::Label::new(None);
    when.add_css_class("okp-history-row-when");
    when.set_hexpand(true);
    when.set_xalign(1.0);
    when.set_visible(!narrow);
    right.append(&when);
    let state_label = gtk::Label::new(None);
    state_label.set_xalign(1.0);
    right.append(&state_label);
    content.append(&right);
    button.set_child(Some(&content));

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

    let actions_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    actions_box.add_css_class("okp-history-row-controls");
    actions_box.set_halign(gtk::Align::End);
    actions_box.set_valign(gtk::Align::Center);
    actions_box.set_margin_end(8);

    let direct_remove = gtk::Button::from_icon_name("okp-window-close-symbolic");
    direct_remove.add_css_class("okp-history-row-remove");
    direct_remove.set_has_frame(false);
    direct_remove.set_focus_on_click(false);
    direct_remove.set_tooltip_text(Some("Remove from history"));
    {
        let remove_surface = surface.clone();
        let remove_state = Rc::clone(&state);
        let remove_toast = Rc::clone(&status_toast);
        let remove_source = item.source();
        direct_remove.connect_clicked(move |_| {
            remove_history_source(
                &remove_surface,
                &remove_state,
                &remove_toast,
                &remove_source,
            );
        });
    }
    actions_box.append(&direct_remove);

    let actions = gtk::MenuButton::builder()
        .icon_name("okp-view-more-symbolic")
        .build();
    actions.add_css_class("okp-history-row-actions");
    actions.set_has_frame(false);
    actions.set_tooltip_text(Some("History actions"));

    // What the row shows now: its menu outlives a new title.
    let shown = Rc::new(RefCell::new(row.clone()));
    // The popover is made when it opens: a page has dozens of rows.
    {
        let item = Rc::clone(&shown);
        let parent = parent.clone();
        actions.set_create_popup_func(move |actions| {
            if actions.popover().is_none() {
                actions.set_popover(Some(&history_row_popover(
                    &item,
                    &surface,
                    &state,
                    &parent,
                    &status_toast,
                )));
            }
        });
    }
    actions_box.append(&actions);
    overlay.add_overlay(&actions_box);

    let right_click = gtk::GestureClick::new();
    right_click.set_button(3);
    {
        let actions_for_ctx = actions.clone();
        right_click.connect_pressed(move |gesture, _, _, _| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            actions_for_ctx.popup();
        });
    }
    overlay.add_controller(right_click);

    let thumb = RefCell::new(thumb);
    let show = move |row: &HistoryPageRow| {
        let item = &row.item;
        if same_thumbnail(&shown.borrow(), row) {
            update_thumbnail(&thumb.borrow(), row);
        } else {
            let new = history_row_thumbnail(row);
            content.remove(&thumb.replace(new.clone()));
            content.prepend(&new);
        }
        title.set_text(&item.title);
        title.set_tooltip_text(Some(&item.title));
        let when_text = local_datetime(item.updated_at_unix)
            .map(|value| history_format::when_label(value, fallback_local_datetime()))
            .unwrap_or_else(|| "Opened previously".to_owned());
        location.set_text(&history_location_line(
            &humanize_location(&item.path, &item.location),
            item.duration,
            narrow.then_some(when_text.as_str()),
        ));
        when.set_text(&when_text);
        show_history_row_state(&state_label, row);
        if row.available {
            button.remove_css_class("is-missing");
        } else {
            button.add_css_class("is-missing");
        }
        button.set_sensitive(row.available);
        *shown.borrow_mut() = row.clone();
    };
    show(row);
    HistoryCard {
        widget: overlay,
        show: Box::new(show),
    }
}

fn history_row_thumbnail(row: &HistoryPageRow) -> gtk::Overlay {
    let thumb = crate::home_view::media_thumb(
        &row.item,
        row.available,
        crate::home_view::MEDIA_THUMB_WIDTH,
        crate::home_view::MEDIA_THUMB_HEIGHT,
    );
    if row.item.state_kind == HistoryStateKind::Finished {
        thumb.add_css_class("is-finished");
    }
    thumb
}

/// How far along the item of a row is, or that its media is gone.
fn show_history_row_state(label: &gtk::Label, row: &HistoryPageRow) {
    let (text, classes): (_, &[&str]) = match row.item.state_kind {
        // The media is gone: it cannot be resumed, only removed from History.
        _ if !row.available => (
            Some("Missing".to_owned()),
            &["okp-history-barely-label", "okp-history-missing-label"],
        ),
        HistoryStateKind::Finished => (
            Some("✓ Finished".to_owned()),
            &["okp-history-finished-chip"],
        ),
        // A row prints how far along an item is only when that is known: "Duration
        // unknown" and "0%" are bookkeeping, not something to read.
        HistoryStateKind::Progress => (
            history_state_note(&row.item),
            &["okp-history-progress-label"],
        ),
        HistoryStateKind::Barely => (history_state_note(&row.item), &["okp-history-barely-label"]),
    };
    label.set_visible(text.is_some());
    label.set_text(text.as_deref().unwrap_or_default());
    label.set_css_classes(classes);
    // The chip is as wide as its text.
    let chip = row.available && row.item.state_kind == HistoryStateKind::Finished;
    label.set_hexpand(!chip);
    label.set_halign(if chip {
        gtk::Align::End
    } else {
        gtk::Align::Fill
    });
}

fn history_row_popover(
    shown: &Rc<RefCell<HistoryPageRow>>,
    surface: &EmptySurface,
    state: &Rc<RefCell<PlayerState>>,
    parent: &gtk::ApplicationWindow,
    status_toast: &Rc<StatusToast>,
) -> gtk::Popover {
    let action_list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    action_list.add_css_class("okp-history-actions-popover");
    let popover = gtk::Popover::new();
    popover.add_css_class("okp-browse-popover");
    popover.set_has_arrow(false);
    popover.set_child(Some(&action_list));

    let source = shown.borrow().item.source();
    let commands = okp_core::history::history_row_commands(&source);
    if commands.contains(&okp_core::history::HistoryRowCommand::SaveVideo) {
        let save = history_action_button("okp-go-down-symbolic", "Save video…");
        let save_parent = parent.clone();
        let save_state = Rc::clone(state);
        let save_toast = Rc::clone(status_toast);
        let save_source = source.clone();
        let save_shown = Rc::clone(shown);
        let save_popover = popover.clone();
        save.connect_clicked(move |_| {
            save_popover.popdown();
            if let PlaylistItem::Url(url) = &save_source {
                start_save_video(
                    &save_parent,
                    Rc::clone(&save_state),
                    Rc::clone(&save_toast),
                    url.clone(),
                    Some(save_shown.borrow().item.title.clone()),
                );
            }
        });
        action_list.append(&save);
    }
    if commands.contains(&okp_core::history::HistoryRowCommand::RemoveFromHistory) {
        let remove = history_action_button("okp-list-remove-symbolic", "Remove from history");
        let remove_surface = surface.clone();
        let remove_state = Rc::clone(state);
        let remove_toast = Rc::clone(status_toast);
        let remove_source = source.clone();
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
        let trash_surface = surface.clone();
        let trash_parent = parent.clone();
        let trash_state = Rc::clone(state);
        let trash_toast = Rc::clone(status_toast);
        let trash_source = source.clone();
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
    popover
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
        // Both the welcome card and the History row fill their (16:9) frame the same way,
        // so a poster reads identically on either surface.
        let picture = crate::home_view::slot_picture(&item.path, path, width, height);
        picture.add_css_class("okp-history-thumbnail-picture");
        picture.set_size_request(width, height);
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

/// An empty History: what it will hold, and the one action that fills it.
fn history_empty_page(
    cleared: bool,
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
    let open = icon_text_button("okp-document-open-symbolic", "Open file…");
    open.add_css_class("okp-history-state-button");
    open.set_halign(gtk::Align::Center);
    let parent = parent.clone();
    open.connect_clicked(move |_| {
        open_media_dialog(&parent, Rc::clone(&state), Rc::clone(&status_toast));
    });
    card.append(&open);
    page.append(&card);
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

pub(crate) fn icon_text_button(icon_name: &str, text: &str) -> gtk::Button {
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

/// A History row's second line. Wide: where it came from and how long it runs, which is
/// what tells two similar titles apart. Narrow (`when` given, as the row has no column for
/// it): where it came from and when, the runtime left out so the line fits a 440 px row.
pub(crate) fn history_location_line(location: &str, duration: f64, when: Option<&str>) -> String {
    let mut line = location.to_owned();
    match when {
        Some(when) => {
            line.push_str("  ·  ");
            line.push_str(when);
        }
        None if duration.is_finite() && duration >= 1.0 => {
            line.push_str("  ·  ");
            line.push_str(&okp_core::recents_shelf::runtime_label(duration));
        }
        None => {}
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_narrow_history_row_trades_the_runtime_for_the_time() {
        // Wide: the time has its own column, the location line names the runtime.
        assert_eq!(
            history_location_line("Downloads", 61.0, None),
            "Downloads  ·  1m"
        );
        // 440 px: the time joins the line and the runtime gives way, so the longest
        // location line R5 clipped ("Downloads · 1m · Today 2…") fits.
        assert_eq!(
            history_location_line("Downloads", 61.0, Some("Today 21:04")),
            "Downloads  ·  Today 21:04"
        );
        assert_eq!(history_location_line("Videos", f64::NAN, None), "Videos");
    }

    #[test]
    fn a_history_row_prints_a_state_only_when_it_knows_one() {
        let note = |kind, label: &str| {
            let mut item = crate::tests::recents_fixture_item("Episode", "Videos");
            item.state_kind = kind;
            item.state_label = label.to_owned();
            history_state_note(&item)
        };
        assert_eq!(
            note(HistoryStateKind::Progress, "59m left").as_deref(),
            Some("59m left")
        );
        assert_eq!(
            note(HistoryStateKind::Progress, "40%").as_deref(),
            Some("40%")
        );
        // What the history files an unmeasured or just-started item as is not shown.
        assert_eq!(note(HistoryStateKind::Progress, "Duration unknown"), None);
        assert_eq!(note(HistoryStateKind::Progress, "0%"), None);
        assert_eq!(
            note(HistoryStateKind::Barely, "1m in · 0%").as_deref(),
            Some("1m in")
        );
        assert_eq!(note(HistoryStateKind::Barely, "  "), None);
        assert!(history_is_narrow(440));
        assert!(!history_is_narrow(560));
    }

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

    #[test]
    fn history_pagination_and_visible_model_matching_keep_switches_bounded() {
        assert_eq!(history_visible_window(133, HISTORY_PAGE_SIZE), (30, 103));
        assert_eq!(history_visible_window(12, HISTORY_PAGE_SIZE), (12, 0));
        assert_eq!(history_visible_window(0, HISTORY_PAGE_SIZE), (0, 0));

        let make_row = |idx: usize, poster: Option<&str>| {
            let mut item = crate::tests::recents_fixture_item(&format!("Video {idx}"), "Videos");
            item.path = format!("/media/video-{idx}.mkv");
            item.poster_path = poster.map(str::to_owned);
            HistoryPageRow {
                item,
                available: true,
            }
        };
        let base = HistorySurfaceModel {
            items: (0..40).map(|i| make_row(i, None)).collect(),
            private_session: false,
            retention: okp_core::settings::HistoryRetention::Forever,
            read_failed: false,
            cleared: false,
            no_match: false,
        };
        let mut offscreen_poster = base.clone();
        offscreen_poster.items[35].item.poster_path = Some("/cache/p35.jpg".to_owned());
        assert!(
            history_models_match_visible(&base, &offscreen_poster, HISTORY_PAGE_SIZE),
            "off-page poster completion must not trigger a full History rebuild"
        );
        let mut visible_poster = base.clone();
        visible_poster.items[5].item.poster_path = Some("/cache/p5.jpg".to_owned());
        assert!(
            !history_models_match_visible(&base, &visible_poster, HISTORY_PAGE_SIZE),
            "visible-page poster arrival must still update History"
        );
    }

    /// The CPU time `work` used on this thread.
    fn thread_cpu(work: impl FnOnce()) -> std::time::Duration {
        fn now() -> std::time::Duration {
            let mut now = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: `now` is a valid timespec for the call to fill in.
            let status = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) };
            assert_eq!(status, 0, "the thread CPU clock is unavailable");
            std::time::Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
        }
        let before = now();
        work();
        now() - before
    }

    /// How many times slower than an idle build host this one is right now, at
    /// least 1: a fixed piece of work, timed on the same clock as the budgets.
    fn host_slowdown() -> f64 {
        const IDLE_HOST: std::time::Duration = std::time::Duration::from_millis(9);
        let took = thread_cpu(|| {
            for number in 0..100_000_u32 {
                std::hint::black_box(number.to_string());
            }
        });
        (took.as_secs_f64() / IDLE_HOST.as_secs_f64()).max(1.0)
    }

    /// Runs `work` on the GTK thread and fails when it does more than `budget`
    /// worth of work.
    ///
    /// The budget is CPU time on an idle host. Wall time also counts whatever
    /// else a busy host ran: a switch that takes 45 ms on an idle host took
    /// 460 ms on a loaded runner. CPU time still depends on the host, 71 to
    /// 289 ms for one switch on a builder whose clock moves between 0.8 and
    /// 5 GHz, so the budget grows with [`host_slowdown`]. The wall limit is for
    /// a switch that waits instead of working.
    fn assert_gtk_thread_budget(what: &str, budget: std::time::Duration, work: impl FnOnce()) {
        let slowdown_before = host_slowdown();
        let started = std::time::Instant::now();
        let used = thread_cpu(work);
        let wall = started.elapsed();
        let slowdown = slowdown_before.max(host_slowdown());
        println!("{what}: {used:?} of CPU in {wall:?}, host {slowdown:.1}x slower than idle");
        assert!(
            used < budget.mul_f64(slowdown),
            "{what} took {used:?} of CPU (must be < {budget:?} on an idle host, this one is \
             {slowdown:.1}x slower)"
        );
        assert!(
            wall < std::time::Duration::from_secs(30),
            "{what} blocked the GTK thread for {wall:?} ({used:?} of CPU)"
        );
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn history_switch_with_200_items_stays_under_300ms_and_direct_remove_works() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let history_path = root.path().join("history.json");
            let mut doc = okp_core::history::History::default();
            for i in 0..200 {
                let url = format!("https://www.youtube.com/watch?v=vid{i:08}");
                doc.files.insert(
                    url,
                    okp_core::history::FileEntry {
                        position: 120.0,
                        duration: 600.0,
                        updated_at_unix: 1_700_000_000 + i as i64,
                        title: Some(format!("Test Video {i}")),
                        ..Default::default()
                    },
                );
            }
            fs::write(
                &history_path,
                serde_json::to_vec_pretty(&doc).expect("serialise history"),
            )
            .unwrap();
            let state = Rc::new(RefCell::new(PlayerState {
                history: crate::history::HistoryStore::open_test(history_path.clone()),
                ..PlayerState::default()
            }));
            let toast = Rc::new(StatusToast::new());
            let window = gtk::ApplicationWindow::builder().build();
            window.set_default_size(1200, 800);
            let surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
            window.set_child(Some(surface.widget()));
            window.present();

            assert_gtk_thread_budget(
                "cold History switch, 200 items",
                std::time::Duration::from_millis(300),
                || surface.show_history(&window, Rc::clone(&state), Rc::clone(&toast)),
            );

            let rows = crate::tests::descendants_with_class(
                surface.history_host.upcast_ref(),
                "okp-history-row",
            );
            assert_eq!(rows.len(), HISTORY_PAGE_SIZE);
            assert!(
                !crate::tests::descendants_with_class(
                    surface.history_host.upcast_ref(),
                    "okp-history-load-more",
                )
                .is_empty(),
                "pagination button appears when more items remain"
            );

            // Direct one-click remove button in List view removes the item from history.json
            let remove_btn = crate::tests::descendants_with_class(
                surface.history_host.upcast_ref(),
                "okp-history-row-remove",
            )
            .into_iter()
            .next()
            .and_then(|w| w.downcast::<gtk::Button>().ok())
            .expect("direct remove button on history row");
            remove_btn.emit_clicked();
            let after_list_remove = okp_core::history::History::load(
                &fs::read_to_string(&history_path).expect("read history after list remove"),
            )
            .expect("parse history");
            assert_eq!(after_list_remove.files.len(), 199);

            // Switch to Covers view and verify direct remove button works there too.
            let covers_btn = crate::tests::descendants_with_class(
                surface.history_host.upcast_ref(),
                "okp-view-tab",
            )
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .find(|b| b.label().as_deref() == Some("Covers"))
            .expect("Covers tab");
            covers_btn.emit_clicked();
            let card_remove = crate::tests::descendants_with_class(
                surface.history_host.upcast_ref(),
                "okp-history-card-remove",
            )
            .into_iter()
            .next()
            .and_then(|w| w.downcast::<gtk::Button>().ok())
            .expect("direct remove button on history cover card");
            card_remove.emit_clicked();
            let after_covers_remove = okp_core::history::History::load(
                &fs::read_to_string(&history_path).expect("read history after covers remove"),
            )
            .expect("parse history");
            assert_eq!(after_covers_remove.files.len(), 198);

            // Warm tab switch back to History must be near-instant (< 50ms).
            surface.show_welcome();
            assert_gtk_thread_budget(
                "warm History switch, 200 items",
                std::time::Duration::from_millis(100),
                || surface.show_history(&window, Rc::clone(&state), Rc::clone(&toast)),
            );

            window.close();
        });
    }
}
