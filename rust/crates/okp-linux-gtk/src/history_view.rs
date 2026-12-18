use super::*;
use okp_core::history_format::{self, HistoryBucket, HistoryStateKind, LocalDateTime};
use okp_core::recents_shelf::{HistoryItem, WelcomeShelf};
use okp_session::history::HistoryPageRow;
use std::time::{SystemTime, UNIX_EPOCH};

const WELCOME_ITEM_LIMIT: usize = 7;
const HISTORY_LOADING_MILLIS: u64 = 180;
const HOME_HERO_HEIGHT: i32 = 300;
/// Where the hero's cover crop sits vertically: 0 keeps the top of the artwork, 0.5 is a
/// centre crop. Film art frames faces and helmets in its upper third, so the macOS hero
/// keeps the top and gives up the ground (#1329).
const HOME_HERO_FOCUS_Y: f64 = 0.2;
pub(crate) const HOME_CARD_WIDTH: i32 = 228;
const HOME_CARD_HEIGHT: i32 = 128;
/// The gap between Home and History cover cards, both ways.
const HOME_CARD_GAP: i32 = 16;
/// The narrowest a cover card may get before a row drops a column.
const HOME_CARD_MIN_WIDTH: i32 = 150;
/// The most cover cards one row holds.
const HOME_CARD_MAX_COLUMNS: i32 = 6;
/// Below this window width Home and History use their compact layout.
const NARROW_CANVAS_WIDTH: i32 = 560;

const HISTORY_WRAPPER_WIDTH: i32 = 1220;
const HISTORY_ROW_MIN_HEIGHT: i32 = 60;
const HISTORY_METADATA_WIDTH: i32 = 104;

fn history_page_width(viewport_width: i32) -> i32 {
    viewport_width.clamp(0, HISTORY_WRAPPER_WIDTH)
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
            self.footer
                .set_visible(!matches!(welcome_model, WelcomeShelf::Empty));
        }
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
        self.footer.set_visible(true);
        self.footer_left_icon
            .set_icon_name(Some("okp-go-previous-symbolic"));
        self.footer_left_label.set_text("Home");
        self.nav_home_button.remove_css_class("is-selected");
        self.nav_history_button.add_css_class("is-selected");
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
        self.nav_home_button.add_css_class("is-selected");
        self.nav_history_button.remove_css_class("is-selected");
        self.footer_left_icon
            .set_icon_name(Some("okp-document-open-recent-symbolic"));
        self.footer_left_label.set_text("History");
        self.footer.set_visible(!matches!(
            self.model.borrow().as_ref(),
            Some(WelcomeShelf::Empty)
        ));
    }

    fn sync_footer(&self, private_session: bool) {
        self.footer_status.set_text(if private_session {
            "Private mode"
        } else {
            "Recording history"
        });
        if private_session {
            self.footer_status.add_css_class("is-private");
        } else {
            self.footer_status.remove_css_class("is-private");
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
            let page = first_run_welcome(parent, Rc::clone(&state), Rc::clone(&status_toast));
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
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.add_css_class("okp-welcome-first-run");
    content.set_halign(gtk::Align::Center);
    content.set_valign(gtk::Align::Center);

    content.append(&launcher_brand_tile(48, "okp-welcome-brand-tile"));
    let title = gtk::Label::new(Some("Welcome to OK Player"));
    title.add_css_class("okp-first-run-title");
    title.set_justify(gtk::Justification::Center);
    reflowing_copy(&title);
    content.append(&title);

    let copy = gtk::Label::new(Some("Open a file to start playing."));
    copy.add_css_class("okp-first-run-copy");
    copy.set_justify(gtk::Justification::Center);
    reflowing_copy(&copy);
    content.append(&copy);

    content.append(&welcome_drop_target(parent, state, status_toast, true));
    content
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
    let narrow = parent.width().max(parent.default_width()) < NARROW_CANVAS_WIDTH;
    if narrow {
        content.add_css_class("is-narrow");
    }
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
        content.append(&home_hero_card(
            hero_item,
            narrow,
            &show_all_button,
            surface.clone(),
            Rc::clone(&state),
            Rc::clone(&status_toast),
        ));
    }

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

    let shelf = cover_card_flow();
    shelf.add_css_class("okp-home-history-shelf");
    // The hero already shows the newest row; the grid continues from the next one.
    for item in items.iter().skip(1) {
        let card_surface = surface.clone();
        let card = home_continuation_card(
            item,
            true,
            move || card_surface.close_browse(),
            Rc::clone(&state),
            Rc::clone(&status_toast),
        );
        shelf.insert(&card, -1);
    }
    history_section.append(&CardGrid::new(&shelf));
    content.append(&history_section);

    (content, show_all_button)
}

pub(crate) fn home_hero_action_label(state_kind: HistoryStateKind) -> &'static str {
    match state_kind {
        HistoryStateKind::Progress => "Resume",
        HistoryStateKind::Finished | HistoryStateKind::Barely => "Play",
    }
}

fn home_hero_card(
    item: &HistoryItem,
    narrow: bool,
    show_all_button: &gtk::Button,
    surface: EmptySurface,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Overlay {
    let hero = gtk::Overlay::new();
    hero.add_css_class("okp-home-hero");
    hero.set_hexpand(true);
    hero.set_halign(gtk::Align::Fill);
    hero.set_size_request(-1, HOME_HERO_HEIGHT);
    hero.set_overflow(gtk::Overflow::Hidden);

    let backdrop = gtk::Box::new(gtk::Orientation::Vertical, 0);
    backdrop.add_css_class("okp-home-hero-backdrop");
    backdrop.set_hexpand(true);
    backdrop.set_vexpand(true);
    backdrop.set_size_request(-1, HOME_HERO_HEIGHT);
    if let Some(path) = item
        .poster_path
        .as_deref()
        .map(Path::new)
        .filter(|path| path.is_file())
    {
        let picture = gtk::Picture::for_filename(path);
        picture.add_css_class("okp-home-hero-picture");
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Fill);
        let artwork = HeroArtwork::new(&picture, HOME_HERO_FOCUS_Y);
        artwork.set_hexpand(true);
        artwork.set_vexpand(true);
        backdrop.append(&artwork);
    }
    hero.set_child(Some(&backdrop));
    if narrow {
        hero.add_css_class("is-narrow");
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

    show_all_button.set_margin_top(24);
    show_all_button.set_margin_end(28);
    hero.add_overlay(show_all_button);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
    body.add_css_class("okp-home-hero-content");
    body.set_halign(gtk::Align::Start);
    body.set_valign(gtk::Align::Center);
    body.set_hexpand(false);

    let eyebrow_text = if item.state_kind == HistoryStateKind::Progress {
        "CONTINUE WATCHING"
    } else {
        "RECENTLY PLAYED"
    };
    let eyebrow = gtk::Label::new(Some(eyebrow_text));
    eyebrow.add_css_class("okp-home-hero-eyebrow");
    eyebrow.set_xalign(0.0);
    body.append(&eyebrow);

    let title = gtk::Label::new(Some(&item.title));
    title.add_css_class("okp-home-hero-title");
    title.set_xalign(0.0);
    title.set_width_chars(1);
    title.set_max_width_chars(28);
    title.set_ellipsize(pango::EllipsizeMode::End);
    body.append(&title);

    let meta_text = if item.duration.is_finite() && item.duration > 0.0 {
        format!(
            "{}  ·  {}",
            item.location,
            okp_core::recents_shelf::runtime_label(item.duration)
        )
    } else {
        item.location.clone()
    };
    let meta = gtk::Label::new(Some(&meta_text));
    meta.add_css_class("okp-home-hero-meta");
    meta.set_xalign(0.0);
    meta.set_width_chars(1);
    meta.set_max_width_chars(44);
    meta.set_ellipsize(pango::EllipsizeMode::Middle);
    body.append(&meta);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    actions.add_css_class("okp-home-hero-actions");
    actions.set_valign(gtk::Align::Center);

    let action_label = home_hero_action_label(item.state_kind);
    let primary = icon_text_button("okp-media-playback-start-symbolic", action_label);
    primary.add_css_class("okp-home-hero-button");
    primary.set_tooltip_text(Some(&okp_core::playlist::history_key_display(&item.path)));
    let source = item.source();
    let click_state = Rc::clone(&state);
    let click_toast = Rc::clone(&status_toast);
    let click_surface = surface;
    primary.connect_clicked(move |_| {
        if load_history_source(&click_state, source.clone()) {
            click_surface.close_browse();
        } else {
            click_toast.show(MISSING_HISTORY_FILE_NOTICE);
        }
    });
    actions.append(&primary);

    let progress_box = gtk::Box::new(gtk::Orientation::Vertical, 5);
    progress_box.set_valign(gtk::Align::Center);
    if item.progress > 0.0 {
        let progress = gtk::ProgressBar::new();
        progress.add_css_class("okp-home-hero-progress");
        progress.set_size_request(148, -1);
        progress.set_fraction(item.progress);
        progress_box.append(&progress);
    }
    let state_text = if item.state_kind == HistoryStateKind::Finished {
        "✓ Finished"
    } else {
        item.state_label.as_str()
    };
    let state_label = gtk::Label::new(Some(state_text));
    state_label.add_css_class("okp-home-hero-state");
    state_label.set_xalign(0.0);
    progress_box.append(&state_label);
    actions.append(&progress_box);

    body.append(&actions);
    hero.add_overlay(&body);
    hero
}

/// One Home card below the hero: a fixed-width tile, never a text-shaped one.
///
/// Every part of the card is bounded to [`HOME_CARD_WIDTH`] so the grid lays the cards out
/// on fixed columns. Both labels carry a Pango bound, so layout dictates the text and the
/// text never dictates layout (#702). `on_opened` runs once the card's entry has loaded.
/// An unavailable entry (a local file that is gone) is shown as Missing and cannot be opened.
pub(crate) fn home_continuation_card(
    item: &HistoryItem,
    available: bool,
    on_opened: impl Fn() + 'static,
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
    thumb_wrap.set_size_request(HOME_CARD_WIDTH, HOME_CARD_HEIGHT);
    thumb_wrap.set_overflow(gtk::Overflow::Hidden);

    // The tile size lives on the button, the content and this frame only, so a grid can
    // retile its cards (`set_cover_card_width`); everything inside fills the frame.
    let placeholder = gtk::Box::new(gtk::Orientation::Vertical, 0);
    placeholder.add_css_class("okp-history-thumbnail-placeholder");
    let icon = gtk::Image::from_icon_name(if available {
        "okp-video-x-generic-symbolic"
    } else {
        "okp-dialog-warning-symbolic"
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
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Cover);
        thumb_wrap.add_overlay(&picture);
    }

    if available && item.progress > 0.0 {
        let progress = gtk::ProgressBar::new();
        progress.add_css_class("okp-recent-progress");
        progress.set_fraction(item.progress);
        progress.set_valign(gtk::Align::End);
        progress.set_halign(gtk::Align::Fill);
        progress.set_margin_start(6);
        progress.set_margin_end(6);
        progress.set_margin_bottom(6);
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

    let state_short = if !available {
        "Missing"
    } else if item.state_kind == HistoryStateKind::Finished {
        "✓ Finished"
    } else {
        item.state_label.as_str()
    };
    let meta = gtk::Label::new(Some(&format!("{state_short} · {}", item.location)));
    meta.add_css_class("okp-recent-location");
    if !available {
        meta.add_css_class("okp-history-missing-label");
        button.add_css_class("is-missing");
        button.set_sensitive(false);
    }
    meta.set_xalign(0.0);
    meta.set_width_chars(1);
    meta.set_max_width_chars(1);
    meta.set_ellipsize(pango::EllipsizeMode::End);
    content.append(&meta);

    button.set_child(Some(&content));
    let source = item.source();
    button.connect_clicked(move |_| {
        if load_history_source(&state, source.clone()) {
            on_opened();
        } else {
            status_toast.show(MISSING_HISTORY_FILE_NOTICE);
        }
    });
    button
}

/// The width and thumbnail height of one cover card when `available` px hold a row.
///
/// Cards take as many columns as tiles near [`HOME_CARD_WIDTH`] fit and then share the
/// row, so a row ends at the grid's edge instead of spreading four 228px tiles over a
/// wide window with 76px gutters. Two columns stay while each card keeps
/// [`HOME_CARD_MIN_WIDTH`], as macOS shows two cards across a 440px window (#1329).
pub(crate) fn cover_card_tile(available: i32) -> (i32, i32) {
    if available <= 0 {
        return (HOME_CARD_WIDTH, HOME_CARD_HEIGHT);
    }
    let pitch = f64::from(HOME_CARD_WIDTH + HOME_CARD_GAP);
    let mut columns = (f64::from(available + HOME_CARD_GAP) / pitch).round() as i32;
    columns = columns.clamp(1, HOME_CARD_MAX_COLUMNS);
    let width_for = |columns: i32| (available - HOME_CARD_GAP * (columns - 1)) / columns;
    if columns < 2 && width_for(2) >= HOME_CARD_MIN_WIDTH {
        columns = 2;
    }
    while columns > 1 && width_for(columns) < HOME_CARD_MIN_WIDTH {
        columns -= 1;
    }
    let width = width_for(columns).max(1);
    (width, cover_card_height(width))
}

/// A cover card's thumbnail height at `width`, keeping the 228x128 tile's proportions.
fn cover_card_height(width: i32) -> i32 {
    (f64::from(width) * f64::from(HOME_CARD_HEIGHT) / f64::from(HOME_CARD_WIDTH)).round() as i32
}

/// Resize a card from [`home_continuation_card`] to a `width` px tile.
pub(crate) fn set_cover_card_width(card: &gtk::Widget, width: i32) {
    let card = card
        .downcast_ref::<gtk::FlowBoxChild>()
        .and_then(|child| child.child())
        .unwrap_or_else(|| card.clone());
    let height = cover_card_height(width);
    card.set_size_request(width, -1);
    if let Some(content) = card
        .downcast_ref::<gtk::Button>()
        .and_then(|button| button.child())
    {
        content.set_size_request(width, -1);
        if let Some(thumb) = content.first_child() {
            thumb.set_size_request(width, height);
        }
    }
}

/// The flow box of a cover-card grid: fixed gaps, cards packed from the start edge.
fn cover_card_flow() -> gtk::FlowBox {
    let flow = gtk::FlowBox::new();
    flow.add_css_class("okp-recents-shelf");
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_homogeneous(true);
    flow.set_min_children_per_line(1);
    flow.set_max_children_per_line(HOME_CARD_MAX_COLUMNS as u32);
    flow.set_column_spacing(HOME_CARD_GAP as u32);
    flow.set_row_spacing(HOME_CARD_GAP as u32);
    flow.set_hexpand(true);
    flow.set_halign(gtk::Align::Fill);
    flow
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

fn welcome_drop_target(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    first_run: bool,
) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class(if first_run {
        "okp-first-run-drop-target"
    } else {
        "okp-welcome-drop-target"
    });
    button.set_has_frame(false);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
    content.set_halign(gtk::Align::Center);
    content.set_valign(gtk::Align::Center);
    if !first_run {
        let icon = gtk::Image::from_icon_name("okp-document-send-symbolic");
        icon.set_pixel_size(22);
        content.append(&icon);
    }
    let primary = gtk::Label::new(Some(if first_run {
        "Open file…"
    } else {
        "Drop a video, folder, or link"
    }));
    primary.add_css_class("okp-drop-primary");
    primary.set_justify(gtk::Justification::Center);
    reflowing_copy(&primary);
    content.append(&primary);
    if first_run {
        let secondary = gtk::Label::new(Some("or drop a file, folder, or link"));
        secondary.add_css_class("okp-drop-secondary");
        secondary.set_justify(gtk::Justification::Center);
        reflowing_copy(&secondary);
        content.append(&secondary);
    }
    button.set_child(Some(&content));
    let parent = parent.clone();
    button.connect_clicked(move |_| {
        open_media_dialog(&parent, Rc::clone(&state), Rc::clone(&status_toast))
    });
    button
}

pub(crate) struct IdleNavWidgets {
    pub(crate) bar: gtk::Box,
    pub(crate) home_button: gtk::Button,
    pub(crate) history_button: gtk::Button,
    pub(crate) return_button: gtk::Button,
    pub(crate) return_label: gtk::Label,
}

pub(crate) fn idle_navigation_bar(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> IdleNavWidgets {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    bar.add_css_class("okp-idle-titlebar");
    bar.add_css_class("okp-top-nav-bar");
    bar.set_hexpand(true);

    let brand = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    brand.set_valign(gtk::Align::Center);
    let mark = canonical_brand_mark(20, 11, "okp-idle-titlebar-mark");
    brand.append(&mark);
    let title = gtk::Label::new(Some("OK Player"));
    title.add_css_class("okp-idle-titlebar-text");
    // Below 560px the brand gives its room to the navigation and the pills tighten, so the
    // bar fits the 381px portrait fit of the smallest supported desktop (#716).
    let narrow_nav = parent.width().max(parent.default_width()) < 560;
    brand.set_visible(!narrow_nav);
    if narrow_nav {
        bar.add_css_class("is-narrow");
    }
    brand.append(&title);
    bar.append(&brand);

    let nav_group = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    nav_group.add_css_class("okp-top-nav-pills");
    nav_group.set_halign(if narrow_nav {
        gtk::Align::Start
    } else {
        gtk::Align::Center
    });
    nav_group.set_valign(gtk::Align::Center);
    nav_group.set_hexpand(true);
    nav_group.set_margin_end(148);
    {
        let nav_brand = brand.clone();
        let nav_bar = bar.clone();
        let nav_box = nav_group.clone();
        parent.connect_default_width_notify(move |win| {
            let narrow = win.width().max(win.default_width()) < 560;
            nav_brand.set_visible(!narrow);
            if narrow {
                nav_bar.add_css_class("is-narrow");
            } else {
                nav_bar.remove_css_class("is-narrow");
            }
            nav_box.set_halign(if narrow {
                gtk::Align::Start
            } else {
                gtk::Align::Center
            });
        });
    }

    let home_button = gtk::Button::with_label("Home");
    home_button.add_css_class("okp-top-nav-button");
    home_button.add_css_class("is-selected");
    home_button.set_has_frame(false);
    nav_group.append(&home_button);

    let history_button = gtk::Button::with_label("History");
    history_button.add_css_class("okp-top-nav-button");
    history_button.set_has_frame(false);
    nav_group.append(&history_button);

    // A label child rather than `label`: a labelled MenuButton adds GTK's own pan-down
    // arrow, which comes from the host icon theme instead of the shipped chrome icons.
    let open_button = gtk::MenuButton::new();
    open_button.set_child(Some(&gtk::Label::new(Some("Open…"))));
    open_button.add_css_class("okp-top-nav-button");
    open_button.set_has_frame(false);
    let open_popover = gtk::Popover::new();
    open_popover.set_has_arrow(false);
    let open_menu = gtk::Box::new(gtk::Orientation::Vertical, 2);
    open_menu.add_css_class("okp-history-actions-popover");

    let open_file_item = history_action_button("okp-document-open-symbolic", "Open File…");
    let of_parent = parent.clone();
    let of_state = Rc::clone(&state);
    let of_toast = Rc::clone(&status_toast);
    let of_popover = open_popover.clone();
    open_file_item.connect_clicked(move |_| {
        of_popover.popdown();
        open_media_dialog(&of_parent, Rc::clone(&of_state), Rc::clone(&of_toast));
    });
    open_menu.append(&open_file_item);

    let open_url_item = history_action_button("okp-insert-link-symbolic", "Open URL…");
    let ou_parent = parent.clone();
    let ou_state = Rc::clone(&state);
    let ou_toast = Rc::clone(&status_toast);
    let ou_popover = open_popover.clone();
    open_url_item.connect_clicked(move |_| {
        ou_popover.popdown();
        open_url_dialog(&ou_parent, Rc::clone(&ou_state), Rc::clone(&ou_toast));
    });
    open_menu.append(&open_url_item);

    open_popover.set_child(Some(&open_menu));
    open_button.set_popover(Some(&open_popover));
    nav_group.append(&open_button);
    bar.append(&nav_group);

    let return_button = gtk::Button::new();
    return_button.add_css_class("okp-return-video-pill");
    return_button.set_has_frame(false);
    return_button.set_valign(gtk::Align::Center);
    return_button.set_margin_end(196);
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
    bar.append(&return_button);

    IdleNavWidgets {
        bar,
        home_button,
        history_button,
        return_button,
        return_label,
    }
}

pub(crate) fn idle_footer_widgets() -> (gtk::Box, gtk::Button, gtk::Image, gtk::Label, gtk::Label) {
    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    footer.add_css_class("okp-idle-footer");
    let left = gtk::Button::new();
    left.add_css_class("okp-idle-footer-button");
    let left_content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let icon = gtk::Image::from_icon_name("okp-document-open-recent-symbolic");
    icon.set_pixel_size(13);
    let label = gtk::Label::new(Some("History"));
    // The label swaps to "Continue watching" on the History page, so bound it: a footer
    // whose minimum width follows its own caption pushes the settings button on the far
    // right past the window edge at narrow widths (#716).
    label.set_ellipsize(pango::EllipsizeMode::End);
    left_content.append(&icon);
    left_content.append(&label);
    left.set_child(Some(&left_content));
    footer.append(&left);

    let status = gtk::Label::new(Some("Recording history"));
    status.add_css_class("okp-idle-footer-status");
    status.set_hexpand(true);
    status.set_halign(gtk::Align::Center);
    // Ambient status prose is the first thing that should give way when the bar runs out
    // of room; the affordances on either side of it are not (#716).
    status.set_ellipsize(pango::EllipsizeMode::End);
    footer.append(&status);
    (footer, left, icon, label, status)
}

pub(crate) fn idle_footer_open_actions(
    footer: &gtk::Box,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    let open_file = icon_text_button("okp-document-open-symbolic", "Open File…");
    open_file.add_css_class("okp-footer-pill-button");
    open_file.set_has_frame(false);
    let of_parent = parent.clone();
    let of_state = Rc::clone(&state);
    let of_toast = Rc::clone(&status_toast);
    open_file.connect_clicked(move |_| {
        open_media_dialog(&of_parent, Rc::clone(&of_state), Rc::clone(&of_toast));
    });
    let open_url = icon_text_button("okp-insert-link-symbolic", "Open URL…");
    open_url.add_css_class("okp-footer-pill-button");
    open_url.set_has_frame(false);
    let ou_parent = parent.clone();
    let ou_state = Rc::clone(&state);
    let ou_toast = Rc::clone(&status_toast);
    open_url.connect_clicked(move |_| {
        open_url_dialog(&ou_parent, Rc::clone(&ou_state), Rc::clone(&ou_toast));
    });
    let inline_footer = parent.width().max(parent.default_width()) >= 560;
    open_file.set_visible(inline_footer);
    open_url.set_visible(inline_footer);
    footer.prepend(&open_file);
    footer.insert_child_after(&open_url, Some(&open_file));
    {
        let f_btn = open_file.clone();
        let u_btn = open_url.clone();
        parent.connect_default_width_notify(move |win| {
            let wide = win.width().max(win.default_width()) >= 560;
            f_btn.set_visible(wide);
            u_btn.set_visible(wide);
        });
    }
}

pub(crate) fn idle_footer_settings_button(
    footer: &gtk::Box,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    let settings = gtk::Button::from_icon_name("okp-emblem-system-symbolic");
    settings.add_css_class("okp-idle-footer-button");
    settings.set_tooltip_text(Some("Settings"));
    let parent = parent.clone();
    settings.connect_clicked(move |_| {
        open_settings_window(&parent, Rc::clone(&state), Rc::clone(&status_toast));
    });
    footer.append(&settings);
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
    back.set_tooltip_text(Some("Back to Home"));
    let back_surface = surface.clone();
    back.connect_clicked(move |_| back_surface.show_welcome());
    header.append(&back);

    let search = chrome_search_entry();
    search.add_css_class("okp-history-search");
    search.set_placeholder_text(Some("Search history"));
    search.set_hexpand(true);
    header.append(&search);

    let narrow_history = parent.width().max(parent.default_width()) < 560;
    if narrow_history {
        header.set_spacing(6);
        header.add_css_class("is-narrow");
        content.add_css_class("is-narrow");
        search.set_width_chars(6);
        search.set_size_request(110, -1);
    }
    let startup_list = env::var("OKP_OPEN_HISTORY_ON_STARTUP")
        .ok()
        .is_some_and(|v| v.eq_ignore_ascii_case("list"));
    let initial_covers = !narrow_history && !startup_list;
    let view_mode = Rc::new(Cell::new(initial_covers)); // true = Covers grid, false = List
    let view_toggle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    view_toggle.add_css_class("okp-settings-segmented");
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

    let private_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    private_box.set_valign(gtk::Align::Center);
    let private_label = gtk::Label::new(Some("Private session"));
    private_label.add_css_class("okp-history-subtitle");
    private_label.add_css_class("okp-history-private-label");
    let private_switch = gtk::Switch::new();
    private_switch.set_active(model.private_session);
    private_switch.set_valign(gtk::Align::Center);
    {
        let ps_state = Rc::clone(&state);
        let ps_surface = surface.clone();
        let ps_parent = parent.clone();
        let ps_toast = Rc::clone(&status_toast);
        private_switch.connect_state_set(move |_, active| {
            set_private_session(&mut ps_state.borrow_mut(), active);
            ps_surface.mark_stale();
            ps_surface.refresh(&ps_parent, &ps_state, Rc::clone(&ps_toast));
            glib::Propagation::Proceed
        });
    }
    private_box.append(&private_label);
    private_box.append(&private_switch);
    header.append(&private_box);
    content.append(&header);

    let subtitle = gtk::Label::new(Some(&history_format::retention_summary(model.retention)));
    subtitle.add_css_class("okp-history-subtitle");
    subtitle.set_xalign(0.0);
    content.append(&subtitle);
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
        content.append(&history_empty_state(model.cleared));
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
        let retention = model.retention;
        let view_mode = Rc::clone(&view_mode);
        move |query: &str| {
            render_history_rows(
                &rows_host,
                &all_items,
                query,
                view_mode.get(),
                surface.clone(),
                Rc::clone(&state),
                &parent,
                Rc::clone(&status_toast),
                retention,
            );
        }
    });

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

#[allow(clippy::too_many_arguments)]
fn render_history_rows(
    host: &gtk::Box,
    items: &[HistoryPageRow],
    query: &str,
    covers_grid: bool,
    surface: EmptySurface,
    state: Rc<RefCell<PlayerState>>,
    parent: &gtk::ApplicationWindow,
    status_toast: Rc<StatusToast>,
    retention: HistoryRetention,
) {
    clear_box(host);
    let query = query.trim().to_lowercase();
    let filtered = items
        .iter()
        .filter(|row| {
            query.is_empty()
                || row.item.title.to_lowercase().contains(&query)
                || row.item.location.to_lowercase().contains(&query)
        })
        .collect::<Vec<_>>();
    if filtered.is_empty() {
        host.append(&history_no_matches_state());
        return;
    }
    let append_group = |target: &gtk::Box, group: &[&HistoryPageRow]| {
        if covers_grid {
            let grid = cover_card_flow();
            for row in group {
                let card_surface = surface.clone();
                grid.insert(
                    &home_continuation_card(
                        &row.item,
                        row.available,
                        move || card_surface.close_browse(),
                        Rc::clone(&state),
                        Rc::clone(&status_toast),
                    ),
                    -1,
                );
            }
            target.append(&CardGrid::new(&grid));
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
    if !query.is_empty() {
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
    let end = gtk::Label::new(Some(&history_format::retention_end_cap(retention)));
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
    let location = gtk::Label::new(Some(&item.location));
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
    if finished {
        overlay.add_css_class("is-finished");
    }
    overlay.set_size_request(width, height);
    let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    frame.add_css_class("okp-history-thumbnail-placeholder");
    frame.set_size_request(width, height);
    let placeholder = gtk::Image::from_icon_name("okp-video-x-generic-symbolic");
    placeholder.add_css_class("okp-history-thumbnail-icon");
    placeholder.set_pixel_size(if width <= 64 { 16 } else { 24 });
    placeholder.set_halign(gtk::Align::Center);
    placeholder.set_valign(gtk::Align::Center);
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
            "Files you open show up in History."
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
    icon_wrap.set_size_request(54, 54);
    icon_wrap.set_halign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(22);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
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

/// Where the hero artwork goes inside a `width` x `height` band: scaled to cover the band,
/// centred horizontally and placed `focus_y` of the way down its overflow (0 keeps the top
/// of the image). Returns the offset and the scaled size.
pub(crate) fn hero_cover_rect(
    width: i32,
    height: i32,
    image_width: i32,
    image_height: i32,
    focus_y: f64,
) -> (f32, f32, i32, i32) {
    if width <= 0 || height <= 0 || image_width <= 0 || image_height <= 0 {
        return (0.0, 0.0, width.max(0), height.max(0));
    }
    let scale = (f64::from(width) / f64::from(image_width))
        .max(f64::from(height) / f64::from(image_height));
    // Rounding keeps the covering side exact and the other at least the band.
    let scaled_width = (f64::from(image_width) * scale).round() as i32;
    let scaled_height = (f64::from(image_height) * scale).round() as i32;
    let x = f64::from(width - scaled_width) / 2.0;
    let y = f64::from(height - scaled_height) * focus_y.clamp(0.0, 1.0);
    (x as f32, y as f32, scaled_width, scaled_height)
}

// GtkPicture's Cover fit always centres its crop. The hero keeps the top of the artwork
// instead, so this wrapper allocates the picture at its covering size and clips it.
mod hero_artwork {
    use super::*;
    use gtk::subclass::prelude::*;
    use gtk::{graphene, gsk};

    #[derive(Default)]
    pub(super) struct HeroArtwork {
        pub(super) picture: RefCell<Option<gtk::Picture>>,
        pub(super) focus_y: Cell<f64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HeroArtwork {
        const NAME: &'static str = "OkpHeroArtwork";
        type Type = super::HeroArtwork;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for HeroArtwork {
        fn dispose(&self) {
            if let Some(picture) = self.picture.take() {
                picture.unparent();
            }
        }
    }

    impl WidgetImpl for HeroArtwork {
        // The artwork fills whatever band it is given and never sizes it.
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let picture = self.picture.borrow();
            let Some(picture) = picture.as_ref() else {
                return;
            };
            let (image_width, image_height) = picture.paintable().map_or((0, 0), |paintable| {
                (paintable.intrinsic_width(), paintable.intrinsic_height())
            });
            let (x, y, scaled_width, scaled_height) =
                hero_cover_rect(width, height, image_width, image_height, self.focus_y.get());
            let transform = gsk::Transform::new().translate(&graphene::Point::new(x, y));
            picture.allocate(scaled_width, scaled_height, -1, Some(transform));
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some(picture) = self.picture.borrow().as_ref() {
                self.obj().snapshot_child(picture, snapshot);
            }
        }
    }
}

glib::wrapper! {
    struct HeroArtwork(ObjectSubclass<hero_artwork::HeroArtwork>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl HeroArtwork {
    fn new(picture: &gtk::Picture, focus_y: f64) -> Self {
        use gtk::subclass::prelude::ObjectSubclassIsExt;

        let artwork: Self = glib::Object::builder().build();
        artwork.set_overflow(gtk::Overflow::Hidden);
        artwork.set_can_target(false);
        picture.set_parent(&artwork);
        artwork.imp().picture.replace(Some(picture.clone()));
        artwork.imp().focus_y.set(focus_y);
        artwork
    }
}

// A FlowBox lays fixed tiles out and spreads what is left between them. This wrapper sees
// the width the grid is given and retiles its cards (`cover_card_tile`) so a row ends at
// the grid's edge.
mod card_grid {
    use super::*;
    use gtk::subclass::prelude::*;

    #[derive(Default)]
    pub(super) struct CardGrid {
        pub(super) flow: RefCell<Option<gtk::FlowBox>>,
        pub(super) tile_width: Cell<i32>,
        pub(super) retile_queued: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CardGrid {
        const NAME: &'static str = "OkpCardGrid";
        type Type = super::CardGrid;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for CardGrid {
        fn dispose(&self) {
            if let Some(flow) = self.flow.take() {
                flow.unparent();
            }
        }
    }

    impl WidgetImpl for CardGrid {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            self.flow
                .borrow()
                .as_ref()
                .map_or((0, 0, -1, -1), |flow| flow.measure(orientation, for_size))
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            if let Some(flow) = self.flow.borrow().as_ref() {
                flow.allocate(width, height, baseline, None);
            }
            // Resizing the cards from inside an allocation would re-enter layout, so the
            // new tile is applied once this frame is done.
            if cover_card_tile(width).0 != self.tile_width.get() && !self.retile_queued.get() {
                self.retile_queued.set(true);
                let grid = self.obj().downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(grid) = grid.upgrade() {
                        grid.retile();
                    }
                });
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some(flow) = self.flow.borrow().as_ref() {
                self.obj().snapshot_child(flow, snapshot);
            }
        }
    }
}

glib::wrapper! {
    struct CardGrid(ObjectSubclass<card_grid::CardGrid>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl CardGrid {
    fn new(flow: &gtk::FlowBox) -> Self {
        use gtk::subclass::prelude::ObjectSubclassIsExt;

        let grid: Self = glib::Object::builder().build();
        grid.set_hexpand(true);
        flow.set_parent(&grid);
        grid.imp().flow.replace(Some(flow.clone()));
        grid.imp().tile_width.set(HOME_CARD_WIDTH);
        grid
    }

    fn retile(&self) {
        use gtk::subclass::prelude::ObjectSubclassIsExt;

        let imp = self.imp();
        imp.retile_queued.set(false);
        let (tile, _) = cover_card_tile(self.width());
        if tile == imp.tile_width.get() {
            return;
        }
        imp.tile_width.set(tile);
        let Some(flow) = imp.flow.borrow().clone() else {
            return;
        };
        let mut child = flow.first_child();
        while let Some(card) = child {
            set_cover_card_width(&card, tile);
            child = card.next_sibling();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_cards_fill_their_row_at_every_canvas_width() {
        // Home at 1280: 40px side padding leaves 1200px. Five 227px cards on 16px gaps end
        // at the edge instead of four 228px tiles spread over 76px gutters.
        assert_eq!(cover_card_tile(1200), (227, 127));
        // History at 1280 (26px page padding inside a 1220px wrapper).
        assert_eq!(cover_card_tile(1168).0, 220);
        // Home at 440 with the 20px compact padding: two cards a row, as on macOS.
        assert_eq!(cover_card_tile(400), (192, 108));
        // The 381px portrait fit still shows two cards.
        assert_eq!(cover_card_tile(341).0, 162);
        // A column goes before a card gets narrower than the floor.
        assert_eq!(cover_card_tile(300).0, 300);
        for available in [300, 341, 400, 640, 900, 1040, 1168, 1200, 1840] {
            let (width, _) = cover_card_tile(available);
            let columns = (available + HOME_CARD_GAP) / (width + HOME_CARD_GAP);
            let used = columns * width + (columns - 1) * HOME_CARD_GAP;
            assert!(
                used <= available,
                "{available}: {columns} x {width}px overflow"
            );
            assert!(
                available - used < columns.max(2) * 2 + HOME_CARD_GAP,
                "{available}: {columns} x {width}px leave {}px unused",
                available - used
            );
            assert!(width >= HOME_CARD_MIN_WIDTH || columns == 1);
            assert!(columns <= HOME_CARD_MAX_COLUMNS);
        }
        assert_eq!(cover_card_tile(0), (HOME_CARD_WIDTH, HOME_CARD_HEIGHT));
    }

    #[test]
    fn hero_artwork_keeps_the_top_of_the_image_in_the_band() {
        // film.png (805x453) across a 1280x300 hero: scaled to 1280x720, the crop starts
        // 20% of the way down the overflow, not in the middle where heads are cut.
        let (x, y, width, height) = hero_cover_rect(1280, 300, 805, 453, HOME_HERO_FOCUS_Y);
        assert_eq!((width, height), (1280, 720));
        assert!(x.abs() < f32::EPSILON);
        assert!((y - (300.0 - 720.0) * 0.2).abs() < 0.01, "{y}");
        // Narrow band: scaled to the height and centred horizontally.
        let (x, y, width, height) = hero_cover_rect(440, 300, 805, 453, HOME_HERO_FOCUS_Y);
        assert_eq!((width, height), (533, 300));
        assert!((x - (440.0 - 533.0) / 2.0).abs() < 0.01, "{x}");
        assert!(y.abs() < f32::EPSILON);
        // No artwork size yet: fill the band.
        assert_eq!(hero_cover_rect(1280, 300, 0, 0, 0.2), (0.0, 0.0, 1280, 300));
    }

    #[test]
    fn gtk_history_geometry_uses_the_desktop_canvas_and_shrinks_to_the_viewport() {
        assert_eq!(history_page_width(1400), HISTORY_WRAPPER_WIDTH);
        assert_eq!(history_page_width(1120), 1120);
        assert_eq!(history_page_width(792), 792);
        assert_eq!(history_page_width(480), 480);
        assert_eq!(HISTORY_ROW_MIN_HEIGHT, 60);
        assert_eq!(HISTORY_METADATA_WIDTH, 104);
    }
}
