//! YouTube inside the browse stack. The same scroller stays alive behind the player.
use super::*;
use okp_core::youtube_browse::{FeedVideo, is_video_id};
use okp_core::youtube_manager::*;
use okp_core::youtube_ranker::*;
use std::rc::Weak;

mod cards;
mod controls;
mod fold;
mod model;
mod shelf;
mod thumbnails;
use model::{Account, Action, KnownChannel, Model, now};
pub(crate) use shelf::settings_section as suggestions_settings_section;

fn row(gap: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, gap)
}
fn column(gap: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, gap)
}
fn label(text: &str, class: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.add_css_class(class);
    l.set_xalign(0.0);
    l
}
fn clip(l: &gtk::Label) {
    l.set_ellipsize(pango::EllipsizeMode::End);
    l.set_width_chars(1);
    l.set_hexpand(true);
}
fn clear(b: &gtk::Box) {
    while let Some(w) = b.first_child() {
        b.remove(&w);
    }
}
fn scroll(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::External)
        .vexpand(true)
        .child(child)
        .build()
}
fn selected(w: &impl IsA<gtk::Widget>, on: bool) {
    if on {
        w.add_css_class("is-selected")
    } else {
        w.remove_css_class("is-selected")
    }
}
fn button(text: &str, tip: &str) -> gtk::Button {
    let b = gtk::Button::with_label(text);
    b.set_has_frame(false);
    b.add_css_class("yt-button");
    b.set_valign(gtk::Align::Center);
    if !tip.is_empty() {
        b.set_tooltip_text(Some(tip));
    }
    b
}
fn menu(text: &str, tip: &str) -> (gtk::MenuButton, gtk::Box) {
    let b = gtk::MenuButton::new();
    b.set_has_frame(false);
    if text == "⋯" {
        b.set_child(Some(&gtk::Image::from_icon_name("okp-view-more-symbolic")));
    } else {
        b.set_label(text);
    }
    b.set_always_show_arrow(false);
    b.add_css_class("yt-menu");
    b.set_tooltip_text(Some(tip));
    b.set_valign(gtk::Align::Center);
    let body = menu_body(&b);
    (b, body)
}
/// The body of a menu button's popover, which is made the first time it is asked for.
fn menu_body(b: &gtk::MenuButton) -> gtk::Box {
    if let Some(body) = b
        .popover()
        .and_then(|pop| pop.child())
        .and_downcast::<gtk::Box>()
    {
        return body;
    }
    let pop = gtk::Popover::new();
    pop.set_has_arrow(false);
    pop.add_css_class("okp-browse-popover");
    let body = column(3);
    body.add_css_class("yt-pop");
    pop.set_child(Some(&body));
    b.set_popover(Some(&pop));
    body
}
#[derive(Default)]
struct Cursor {
    index: usize,
    scroll: f64,
}
impl Cursor {
    fn step(&mut self, delta: isize, len: usize) {
        self.index = self
            .index
            .saturating_add_signed(delta)
            .min(len.saturating_sub(1));
    }
    fn restore(&self, upper: f64, page: f64) -> f64 {
        self.scroll.clamp(0., (upper - page).max(0.))
    }
}

pub(crate) struct YoutubeView {
    pub page: gtk::Box,
    pub on_played: RefCell<Option<Box<dyn Fn()>>>,
    window: gtk::ApplicationWindow,
    player: Weak<RefCell<PlayerState>>,
    toast: Rc<StatusToast>,
    #[cfg(test)]
    _store_dir: tempfile::TempDir,
    data: RefCell<Model>,
    writer: Arc<model::CacheWriter>,
    channel: KnownChannel,
    client: RefCell<okp_core::youtube_browse::YoutubeBrowseClient>,
    /// The newest look at who is signed in. Reading a page does not call it off.
    looks: Cell<u64>,
    /// The look under way draws and reads the page also when nothing changed.
    look_anew: Cell<bool>,
    generation: Cell<u64>,
    busy: Cell<bool>,
    /// The list of channels is being read, page by page. Any other page comes in between and
    /// ends that, so the list is begun again after it.
    reads_channels: Cell<bool>,
    started: Cell<bool>,
    /// The window width the page was built for ahead of its first visit.
    prepared: Cell<i32>,
    width: Cell<i32>,
    drawer: Cell<bool>,
    rail: gtk::ScrolledWindow,
    navigation: gtk::Box,
    pane: gtk::Box,
    header: gtk::Box,
    filters: gtk::Box,
    search: gtk::Entry,
    banner: gtk::Box,
    shelf_slot: gtk::Revealer,
    shelf_box: gtk::Box,
    shelf: RefCell<shelf::Shelf>,
    feed: gtk::Box,
    scroller: gtk::ScrolledWindow,
    footer: gtk::Label,
    cursor: RefCell<Cursor>,
    cards: RefCell<Vec<(gtk::Box, FeedVideo)>>,
    built: RefCell<Option<cards::BuiltFeed>>,
    limit: Cell<usize>,
    thumbnails: Rc<thumbnails::Thumbnails>,
    restore_id: Cell<u64>,
    progress_changed: Cell<bool>,
    channel_filter: gtk::Entry,
    channel_list: gtk::Box,
    channel_rows: RefCell<controls::ChannelRows>,
}

const BATCH: usize = 60;
/// What is off screen is built after the page switch, so that it cannot slow it down.
const FILL_DELAY: Duration = Duration::from_millis(120);
impl YoutubeView {
    pub fn new(
        window: &gtk::ApplicationWindow,
        player: &Rc<RefCell<PlayerState>>,
        toast: Rc<StatusToast>,
    ) -> Rc<Self> {
        let page = row(0);
        page.set_margin_top(okp_core::shell_layout::TOP_BAR_HEIGHT);
        page.add_css_class("yt-page");
        let rail_body = column(2);
        rail_body.add_css_class("yt-rail-body");
        let rail = scroll(&rail_body);
        rail.set_width_request(220);
        rail.add_css_class("yt-rail");
        page.append(&rail);
        let pane = column(0);
        pane.set_hexpand(true);
        page.append(&pane);
        let header = row(6);
        header.add_css_class("yt-header");
        pane.append(&header);
        let filters = row(5);
        filters.add_css_class("yt-filters");
        pane.append(&filters);
        let search = gtk::Entry::builder()
            .placeholder_text("Filter feed  ·  Enter to search YouTube")
            .hexpand(true)
            .width_chars(1)
            .build();
        search.add_css_class("yt-search");
        header.append(&search);
        let feed = column(10);
        feed.add_css_class("yt-feed");
        let banner = column(2);
        pane.append(&banner);
        // The shelf comes and goes above the feed, which knows nothing of it.
        let shelf_box = column(6);
        shelf_box.add_css_class("yt-shelf");
        shelf_box.set_visible(false);
        let content = column(0);
        let shelf_slot = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .child(&shelf_box)
            .build();
        content.append(&shelf_slot);
        content.append(&feed);
        let scroller = scroll(&content);
        scroller.set_focusable(true);
        pane.append(&scroller);
        let footer = label(
            "J / K   Move     Enter   Play     Q   Up Next     L   Later     M   Viewed     S   Favorite     + / −   Like     H   Hide     Z   Undo",
            "yt-footer",
        );
        clip(&footer);
        pane.append(&footer);
        let channel_filter = gtk::Entry::builder()
            .placeholder_text("Filter channels")
            .width_chars(1)
            .build();
        channel_filter.add_css_class("yt-search");
        let navigation = column(2);
        let channel_list = column(1);
        rail_body.append(&navigation);
        rail_body.append(&channel_filter);
        rail_body.append(&channel_list);
        #[cfg(test)]
        let dir = tempfile::tempdir().expect("isolated YouTube store");
        #[cfg(test)]
        let store = YoutubeManagerStore::new(dir.path());
        #[cfg(not(test))]
        let store = YoutubeManagerStore::new(
            okp_core::AppIdentity::linux().dir_under(&glib::user_state_dir()),
        );
        let view = Rc::new(Self {
            #[cfg(test)]
            _store_dir: dir,
            window: window.clone(),
            player: Rc::downgrade(player),
            page,
            toast,
            on_played: RefCell::default(),
            data: RefCell::new(Model::open(store, player.borrow().private_session)),
            writer: Arc::default(),
            channel: KnownChannel::default(),
            client: RefCell::default(),
            looks: Cell::default(),
            look_anew: Cell::default(),
            started: Cell::new(false),
            prepared: Cell::new(-1),
            busy: Cell::default(),
            reads_channels: Cell::default(),
            generation: Cell::default(),
            width: Cell::new(0),
            drawer: Cell::default(),
            rail,
            navigation,
            pane,
            header,
            filters,
            search,
            banner,
            shelf_slot,
            shelf_box,
            shelf: RefCell::default(),
            feed,
            scroller,
            footer,
            cursor: RefCell::default(),
            cards: RefCell::default(),
            built: RefCell::default(),
            limit: Cell::new(BATCH),
            thumbnails: Rc::default(),
            restore_id: Cell::default(),
            progress_changed: Cell::default(),
            channel_filter,
            channel_list,
            channel_rows: RefCell::default(),
        });
        for entry in [&view.search, &view.channel_filter] {
            let weak = Rc::downgrade(&view);
            let keys = gtk::EventControllerKey::new();
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape
                    && let Some(v) = weak.upgrade()
                {
                    v.search.set_text("");
                    v.channel_filter.set_text("");
                    if v.drawer.replace(false) {
                        v.render();
                    }
                    v.scroller.grab_focus();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            entry.add_controller(keys);
        }
        let weak = Rc::downgrade(&view);
        view.search.connect_changed(move |_| {
            if let Some(v) = weak.upgrade() {
                v.reset();
                v.render_feed();
            }
        });
        let weak = Rc::downgrade(&view);
        view.search.connect_activate(move |_| {
            if let Some(v) = weak.upgrade() {
                v.search_global();
            }
        });
        let weak = Rc::downgrade(&view);
        view.channel_filter.connect_changed(move |_| {
            if let Some(v) = weak.upgrade() {
                v.channels();
            }
        });
        let weak = Rc::downgrade(&view);
        view.scroller.vadjustment().connect_value_changed(move |a| {
            if let Some(v) = weak.upgrade()
                && v.page.is_mapped()
                && a.upper() > a.page_size()
            {
                v.cursor.borrow_mut().scroll = a.value();
                v.thumbnails.pump(&v.scroller);
            }
        });
        let weak = Rc::downgrade(&view);
        view.page.connect_map(move |_| {
            if let Some(v) = weak.upgrade() {
                v.refresh_if_changed();
                v.restore();
            }
        });
        let weak = Rc::downgrade(&view);
        view.window.connect_is_active_notify(move |win| {
            if win.is_active()
                && let Some(v) = weak.upgrade()
                && v.page.is_mapped()
                && v.started.get()
                && !v.busy.get()
            {
                v.identify(false);
            }
        });
        view
    }
    fn action(
        self: &Rc<Self>,
        text: &str,
        tip: &str,
        f: impl Fn(&Rc<Self>) + 'static,
    ) -> gtk::Button {
        let b = button(text, tip);
        let weak = Rc::downgrade(self);
        b.connect_clicked(move |b| {
            if let Some(pop) = b
                .ancestor(gtk::Popover::static_type())
                .and_downcast::<gtk::Popover>()
            {
                pop.popdown();
            }
            if let Some(v) = weak.upgrade() {
                f(&v);
            }
        });
        b
    }
    fn reset(&self) {
        self.cards.borrow_mut().clear();
        self.cursor.replace(Cursor::default());
        self.limit.set(BATCH);
        self.scroller.vadjustment().set_value(0.);
    }
    fn restore(self: &Rc<Self>) {
        let y = self.cursor.borrow().scroll;
        let id = self.restore_id.get() + 1;
        self.restore_id.set(id);
        let weak = Rc::downgrade(self);
        // A frame after allocation, so both the viewport and all aspect frames have bounds.
        let allocated = Cell::new(false);
        self.scroller.add_tick_callback(move |scroller, _| {
            if !allocated.replace(true) {
                return glib::ControlFlow::Continue;
            }
            if let Some(v) = weak.upgrade()
                && v.restore_id.get() == id
            {
                let a = scroller.vadjustment();
                let cursor = Cursor {
                    scroll: y,
                    ..Default::default()
                };
                a.set_value(cursor.restore(a.upper(), a.page_size()));
                v.thumbnails.pump(scroller);
            }
            glib::ControlFlow::Break
        });
    }
    pub fn resize(self: &Rc<Self>, width: i32) {
        let previous = self.pane_width();
        let old = self.width.replace(width);
        if old == width || !self.started.get() {
            return;
        }
        let current = self.pane_width();
        if (old < 760) == (width < 760)
            && [580, 600, 770, 820, 850]
                .into_iter()
                .all(|point| (previous < point) == (current < point))
            && (self.data.borrow().prefs.view_mode != ViewMode::Grid
                || cards::grid_columns(previous) == cards::grid_columns(current))
        {
            return;
        }
        if width >= 760 {
            self.drawer.set(false);
        }
        self.render();
    }
    /// The watch history was cleared. `false` when the files could not be changed.
    pub fn clear_watched(self: &Rc<Self>) -> bool {
        self.writer.invalidate(); // a feed still being written has the progress in it
        let cleared = self.data.borrow_mut().clear_watched();
        self.progress_changed.set(true);
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(v) = weak.upgrade().filter(|v| v.page.is_mapped()) {
                v.refresh_if_changed();
            }
        });
        cleared
    }
    pub fn refresh_if_changed(self: &Rc<Self>) {
        if self.started.get() && self.progress_changed.replace(false) {
            // Only what a watched video changes: its card and the unwatched counts.
            self.render_rail();
            self.render_feed();
        }
    }
    /// Build the page before its first visit, from the saved feed: no request is made.
    pub fn prepare(self: &Rc<Self>, width: i32) {
        if self.started.get() {
            return;
        }
        let load = self.account();
        let weak = Rc::downgrade(self);
        let look = self.look();
        glib::spawn_future_local(async move {
            let account = gtk::gio::spawn_blocking(load).await.unwrap_or_default();
            if let Some(v) = weak
                .upgrade()
                .filter(|v| v.looks.get() == look && !v.started.get())
            {
                v.recognise(&account);
                v.width.set(width);
                v.prepared.set(width);
                v.render();
                // The viewer's own service, and not YouTube: with its answer there already, the
                // shelf opens with the page and does not push the feed down a moment later.
                v.ask_for_suggestions();
            }
        });
    }
    pub fn shown(self: &Rc<Self>) {
        if !self.started.replace(true) {
            self.progress_changed.set(false);
            if self.prepared.get() == self.width.get() {
                self.render_rail();
                self.render_feed();
                self.complete_first_screen();
            } else {
                self.render();
            }
            // Who is signed in changes the page: not in the middle of the switch to it.
            let weak = Rc::downgrade(self);
            glib::timeout_add_local_once(FILL_DELAY, move || {
                if let Some(v) = weak.upgrade() {
                    v.identify(true);
                }
            });
        } else {
            self.refresh_if_changed();
            if !self.busy.get() {
                self.identify(false);
            }
        }
        self.restore();
        // Not in the middle of the switch to the page.
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(FILL_DELAY, move || {
            if let Some(v) = weak.upgrade() {
                v.ask_for_suggestions();
            }
        });
    }
    fn path(&self) -> Option<PathBuf> {
        let p = self.player.upgrade()?;
        let p = p.borrow();
        if p.private_session
            || p.settings.youtube_cookies_source() != okp_core::settings::YoutubeCookiesSource::File
        {
            return None;
        }
        p.settings.youtube_cookies_file()
    }
    pub fn set_private(self: &Rc<Self>, private: bool) {
        if self.data.borrow().private == private {
            return;
        }
        self.end_session();
        self.close_shelf();
        self.thumbnails.clear();
        self.data.borrow_mut().change_session(private);
        self.prepared.set(-1);
        self.reset();
        self.search.set_text("");
        self.channel_filter.set_text("");
        if self.started.get() {
            self.render();
            if !private {
                let v = self.clone();
                glib::idle_add_local_once(move || {
                    v.identify(true);
                    v.ask_for_suggestions();
                });
            }
        }
    }
    /// Nothing that is still being read or written counts from here on.
    fn end_session(&self) {
        self.look();
        self.generation.set(self.generation.get() + 1);
        self.busy.set(false);
        self.reads_channels.set(false);
        model::end_session(&self.channel, &self.writer);
    }
    fn permit(&self) -> model::Permit {
        self.channel.permit(self.client.borrow().clone())
    }
    /// Reads the sign-in on another thread, and not once the session has ended.
    fn account(&self) -> impl FnOnce() -> Account + Send + use<> {
        let (path, permit) = (self.path(), self.permit());
        move || Account::known(path, &permit)
    }
    fn look(&self) -> u64 {
        self.looks.set(self.looks.get() + 1);
        self.looks.get()
    }
    /// The settings name another sign-in or none: what the one before showed goes at once,
    /// and comes back when it turns out to be the same.
    pub fn account_changed(self: &Rc<Self>) {
        if self.is_private() {
            return;
        }
        self.end_session();
        self.data.borrow_mut().hide_account_lists();
        if self.started.get() {
            self.render();
            self.identify(true);
        } else if self.prepared.get() > 0 {
            self.prepare(self.prepared.get());
        }
    }
    fn is_private(&self) -> bool {
        self.data.borrow().private
            || self
                .player
                .upgrade()
                .is_none_or(|p| p.borrow().private_session)
    }
    /// Whether the page has something else to draw for the one who is signed in.
    fn recognise(self: &Rc<Self>, account: &Account) -> bool {
        // A private session reads no account, which is not the same as having none.
        if self.is_private() {
            return false;
        }
        let (changed, written) = self.data.borrow_mut().identify(account, &self.writer);
        if written == Some(false) {
            self.toast.show("Could not save the feed cache");
        }
        changed
    }
    fn identify(self: &Rc<Self>, initial: bool) {
        if self.is_private() {
            return;
        }
        let load = self.account();
        let weak = Rc::downgrade(self);
        let epoch = self.generation.get();
        let look = self.look();
        // A look that a newer one replaces leaves it what it had to do.
        self.look_anew.set(self.look_anew.get() || initial);
        glib::spawn_future_local(async move {
            let account = gtk::gio::spawn_blocking(load).await.unwrap_or_default();
            let Some(v) = weak.upgrade().filter(|v| v.looks.get() == look) else {
                return;
            };
            let signed = account.signed();
            let changed = v.recognise(&account);
            if !v.look_anew.replace(false) && !changed {
                return;
            }
            if changed {
                v.render();
            } else {
                v.render_feed();
            }
            // The viewer opened something meanwhile: that is read first.
            if signed && v.generation.get() == epoch {
                if !v
                    .data
                    .borrow()
                    .cache
                    .is_fresh(&FeedKey::Subscriptions, now())
                {
                    v.fetch_page(Some(FeedKey::Subscriptions), None, Some(account));
                } else if !v.data.borrow().cache.channels_fresh(now()) {
                    v.fetch_page(None, None, Some(account));
                }
            }
        });
    }
    fn fetch(self: &Rc<Self>, key: Option<FeedKey>, token: Option<String>) {
        self.fetch_page(key, token, None);
    }
    fn fetch_page(
        self: &Rc<Self>,
        key: Option<FeedKey>,
        token: Option<String>,
        account: Option<Account>,
    ) {
        let private = self.data.borrow().private;
        if !self.data.borrow().signed && matches!(key, None | Some(FeedKey::Subscriptions)) {
            return;
        }
        let name = match &key {
            Some(FeedKey::Channel(id)) => self.data.borrow().channel_name(id),
            _ => String::new(),
        };
        let epoch = self.generation.get() + 1;
        self.generation.set(epoch);
        self.busy.set(true);
        if key.is_none() {
            self.reads_channels.set(true);
        }
        self.toolbar();
        let search = matches!(key, Some(FeedKey::Search(_)));
        let of_account = matches!(key, None | Some(FeedKey::Subscriptions));
        let path = if of_account { self.path() } else { None };
        let first = token.is_none();
        let channels = key == Some(FeedKey::Subscriptions) && first;
        // The rest of a list that was begun as an unknown channel goes on as it is.
        let ask = channels
            || !self
                .data
                .borrow()
                .cache
                .owner()
                .ends_with(okp_core::youtube_channel::UNKNOWN_CHANNEL);
        let load = self.account();
        let permit = self.permit();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let mut account = account.unwrap_or_default();
            if of_account && !private {
                let (naming, file) = (permit.clone(), path.clone());
                let named = gtk::gio::spawn_blocking(move || {
                    if !account.signed() {
                        account = load();
                    }
                    account.name_channel(&naming, ask);
                    let ours = naming.holds() && account.still_at(file);
                    (account, ours)
                })
                .await;
                let Some(v) = weak.upgrade() else {
                    return;
                };
                let Ok((named, ours)) = named else {
                    if v.generation.get() == epoch {
                        v.busy.set(false);
                        v.toast.show("Could not load YouTube");
                        v.render();
                    }
                    return;
                };
                // Also when the viewer has gone on to something else: the lists of another
                // channel go now, and not only when those of this one have come.
                if ours && permit.holds() && v.recognise(&named) {
                    v.render();
                }
                if v.generation.get() != epoch {
                    return;
                }
                if !ours {
                    // The file has another sign-in by now: ask as that one.
                    v.busy.set(false);
                    v.reads_channels.set(false);
                    v.identify(true);
                    return;
                }
                if !v.data.borrow().fits(&named, key.as_ref(), first) {
                    v.read_anew(named);
                    return;
                }
                account = named;
            }
            let result = gtk::gio::spawn_blocking(move || {
                let reply = account.fetch(&permit, key.as_ref(), &name, token.as_deref(), private);
                let ours = !of_account || private || !permit.holds() || account.still_at(path);
                (account, key, reply, ours)
            })
            .await;
            let Some(v) = weak.upgrade().filter(|v| v.generation.get() == epoch) else {
                return;
            };
            v.busy.set(false);
            if !of_account {
                // Skipped while this was read. After a refusal the viewer asks again.
                if v.data.borrow().signed {
                    v.identify(false);
                }
            } else if let Ok((account, _, _, true)) = &result {
                v.recognise(account);
            }
            match result {
                // The file has another sign-in by now: ask as that one.
                Ok((.., false)) => {
                    v.reads_channels.set(false);
                    v.identify(true);
                }
                Ok((account, key, Ok(page), true)) => {
                    if of_account && !private {
                        if !v.data.borrow().fits(&account, key.as_ref(), first) {
                            v.read_anew(account);
                            return;
                        }
                        let owner = v.data.borrow().owner_for(&account);
                        v.data.borrow_mut().cache.claim(&owner);
                    }
                    if !v.data.borrow_mut().page(key.as_ref(), &page, first) {
                        return;
                    }
                    v.save_cache();
                    let next = if key.is_none() {
                        v.reads_channels.set(page.continuation.is_some());
                        page.continuation
                    } else {
                        None
                    };
                    v.render();
                    if channels || next.is_some() {
                        v.fetch_page(None, next, Some(account));
                    } else if v.reads_channels.get() {
                        v.fetch(None, None);
                    }
                }
                Ok((_, key, Err(error), true)) => {
                    if key.is_none() {
                        v.reads_channels.set(false); // the next Refresh asks again
                    }
                    if !search
                        && matches!(
                            error,
                            okp_core::youtube_browse::BrowseError::SessionExpired { .. }
                                | okp_core::youtube_browse::BrowseError::SignInRequired
                        )
                    {
                        v.data.borrow_mut().signed = false;
                    }
                    v.toast.show(error.user_message());
                    v.render();
                }
                Err(_) => {
                    v.toast.show("Could not load YouTube");
                    v.render();
                }
            }
        });
    }
    /// The lists there were are gone or of another channel: the videos come first, and the
    /// channels after them.
    fn read_anew(self: &Rc<Self>, account: Account) {
        self.busy.set(false);
        self.reads_channels.set(false);
        self.fetch_page(Some(FeedKey::Subscriptions), None, Some(account));
    }
    fn save_cache(self: &Rc<Self>) {
        let m = self.data.borrow();
        if m.private {
            return;
        }
        let cache = m.cache.clone();
        let store = m.store.clone();
        let writer = self.writer.clone();
        let ticket = writer.ticket();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let written = gtk::gio::spawn_blocking(move || writer.write(ticket, &store, &cache))
                .await
                .unwrap_or(false);
            if !written && let Some(v) = weak.upgrade() {
                v.toast.show("Could not save the feed cache");
            }
        });
    }
    fn navigate(self: &Rc<Self>, feed: FeedKind) {
        self.drawer.set(false);
        let remote = matches!(feed, FeedKind::Search(_) | FeedKind::Channel(_));
        self.data.borrow_mut().feed = feed;
        self.search.set_text("");
        self.reset();
        self.render();
        self.scroller.grab_focus();
        let key = self.data.borrow().key();
        if remote
            || (key.is_some()
                && self
                    .data
                    .borrow()
                    .cache
                    .feed(&FeedKey::Subscriptions)
                    .is_none())
        {
            self.fetch(key, None);
        }
    }
    fn search_global(self: &Rc<Self>) {
        let q = self.search.text();
        let q = q.trim();
        if q.is_empty() {
            self.search.grab_focus();
            return;
        }
        self.navigate(FeedKind::Search(q.to_owned()));
    }
    fn render(self: &Rc<Self>) {
        let narrow = self.width.get() < 760;
        let rail = if narrow {
            self.drawer.get()
        } else {
            self.data.borrow().prefs.rail_visible
        };
        self.rail.set_visible(rail);
        self.pane.set_visible(!narrow || !rail);
        self.rail.set_hexpand(narrow);
        self.footer.set_visible(self.pane_width() >= 820);
        self.toolbar();
        self.render_rail();
        self.render_feed();
    }
    fn pane_width(&self) -> i32 {
        self.width.get() - if self.rail.is_visible() { 220 } else { 0 }
    }
    fn edit(self: &Rc<Self>, edit: impl FnOnce(&mut YoutubeUserState)) {
        if self.data.borrow_mut().manager.edit(edit).is_ok() {
            self.commit();
        }
    }
    fn prefs(self: &Rc<Self>, update: impl FnOnce(&mut ViewPrefs)) {
        let mut m = self.data.borrow_mut();
        update(&mut m.prefs);
        let prefs = m.prefs.clone();
        drop(m);
        if self.data.borrow().writable() {
            self.edit(|s| s.set_view_prefs(prefs, now()));
        } else {
            self.render();
        }
    }
    fn commit(self: &Rc<Self>) {
        if !self.data.borrow_mut().save() {
            self.toast.show("Could not save YouTube changes");
        }
        self.render();
    }
    fn apply(self: &Rc<Self>, a: TriageAction) {
        let tip = a.label();
        // The card goes away at once, so the way back is where the eyes are.
        let hides = matches!(a, TriageAction::HideVideo { hidden: true, .. });
        let result = self.data.borrow_mut().manager.apply(a, now());
        if result == Ok(true) {
            if hides {
                let weak = Rc::downgrade(self);
                self.toast.show_with_action(tip, "Undo", move || {
                    if let Some(view) = weak.upgrade() {
                        view.dispatch(Action::Undo);
                    }
                });
            } else {
                self.toast.show(tip);
            }
            self.commit();
        }
    }
    /// `us_key` is the US key in the same place, for a layout without Latin letters.
    pub fn key(self: &Rc<Self>, key: gdk::Key, us_key: Option<&str>) -> bool {
        let Some(a) = Action::pressed(key, us_key) else {
            return false;
        };
        self.dispatch(a);
        true
    }
    fn open(&self, video: &FeedVideo) {
        let Some(player) = self.player.upgrade() else {
            return;
        };
        let cover = player.borrow().picture_cover.clone();
        let picture = video.thumbnail_url.as_deref();
        if let Some(cover) = cover
            && let Some(picture) = picture.and_then(|url| self.thumbnails.loaded(url))
        {
            cover.offer(video.watch_url(), picture);
        }
        let url = video.watch_url();
        let refused = route_open_url_text(&player, url.clone());
        if refused.is_none() {
            // The page is not read yet, and the card knows its name.
            let mut player = player.borrow_mut();
            player.playlist.set_url_title(url, video.title.clone());
        }
        if let Some(message) = refused {
            self.toast.show(&message);
        } else if let Some(played) = self.on_played.borrow().as_ref() {
            played();
        }
    }
    fn dispatch(self: &Rc<Self>, action: Action) {
        use Action::*;
        match action {
            Rail => {
                if self.width.get() < 760 {
                    self.drawer.set(!self.drawer.get());
                    self.render();
                } else {
                    self.prefs(|p| p.rail_visible = !p.rail_visible);
                }
                return;
            }
            Search => {
                self.drawer.set(false);
                self.pane.set_visible(true);
                if self.width.get() < 760 {
                    self.rail.set_visible(false);
                }
                self.search.grab_focus();
                return;
            }
            Next | Previous => {
                self.complete_feed();
                let len = self.cards.borrow().len();
                if action == Next
                    && self.cursor.borrow().index + 1 == len
                    && len == self.limit.get()
                {
                    self.limit.set(len + BATCH);
                    self.render_feed();
                    self.cursor.borrow_mut().step(1, self.cards.borrow().len());
                    let weak = Rc::downgrade(self);
                    glib::timeout_add_local_once(Duration::from_millis(60), move || {
                        if let Some(v) = weak.upgrade() {
                            v.highlight(true);
                        }
                    });
                    return;
                }
                self.cursor
                    .borrow_mut()
                    .step(if action == Next { 1 } else { -1 }, len);
                self.highlight(true);
                return;
            }
            Undo => {
                if self.data.borrow_mut().manager.undo(now()).is_some() {
                    self.toast.show("Undone");
                    self.commit();
                }
                return;
            }
            _ => {}
        }
        let Some(video) = self
            .cards
            .borrow()
            .get(self.cursor.borrow().index)
            .map(|(_, v)| v.clone())
        else {
            return;
        };
        if !is_video_id(&video.video_id) {
            return;
        }
        let Some(player) = self.player.upgrade() else {
            return;
        };
        match action {
            Play => self.open(&video),
            Queue => {
                let url = video.watch_url();
                let message = match queue_playlist_items(
                    &player,
                    vec![PlaylistItem::Url(url.clone())],
                    QueueInsertMode::Append,
                ) {
                    QueueOutcome::Queued(_) => {
                        player.borrow_mut().playlist.set_url_title(url, video.title);
                        "Added to Up Next"
                    }
                    QueueOutcome::AlreadyQueued => "Already in Up Next",
                    QueueOutcome::NothingLoaded => "Start playback to add to Up Next",
                    QueueOutcome::NothingQueueable => "Could not add this video",
                };
                self.toast.show(message);
            }
            _ => {
                let a = action.triage(&video, self.data.borrow().manager.state());
                if let Some(a) = a {
                    self.apply(a);
                }
            }
        }
    }
    pub fn progress(
        self: &Rc<Self>,
        source: &PlaylistItem,
        pos: f64,
        duration: f64,
        finished: bool,
    ) {
        let PlaylistItem::Url(url) = source else {
            return;
        };
        let Some(id) = okp_core::youtube_access::youtube_video_id(url) else {
            return;
        };
        let (changed, completed_now) = {
            let mut m = self.data.borrow_mut();
            let channel = m.cache.find_video(&id).and_then(|v| v.channel_id.clone());
            let was_completed = m.manager.state().is_completed(&id);
            if m.manager
                .record_playback(&id, channel.as_deref(), pos, duration, finished, now())
            {
                if !m.save() {
                    self.toast.show("Could not save YouTube progress");
                }
                (true, !was_completed && m.manager.state().is_completed(&id))
            } else {
                (false, false)
            }
        };
        if changed {
            self.progress_changed.set(true);
        }
        if completed_now {
            self.suggestion_seen(&id);
        }
        // Watching past the completion mark leaves the Unwatched list at once, the same as
        // playing to the end (#1419): a viewer who stops in the closing credits has watched it.
        if (finished || completed_now)
            && self.started.get()
            && self.page.is_mapped()
            && self.progress_changed.replace(false)
        {
            self.render();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{on_gtk_thread, settle_main_loop};

    #[test]
    #[ignore = "needs a display server"]
    fn youtube_controls_keep_enter() {
        on_gtk_thread(|| {
            let window = gtk::Window::new();
            for control in [
                gtk::Button::new().upcast::<gtk::Widget>(),
                menu("More", "Actions").0.upcast(),
            ] {
                window.set_child(Some(&control));
                window.present();
                assert!(control.grab_focus());
                for key in [gdk::Key::Return, gdk::Key::KP_Enter] {
                    assert!(crate::keyboard::youtube_control_owns_key(&window, key));
                }
            }
            window.close();
        });
    }

    #[test]
    #[ignore = "needs a display server"]
    fn youtube_fetch_updates_preserve_entry_focus() {
        on_gtk_thread(|| {
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let window = gtk::ApplicationWindow::builder().build();
            let view = YoutubeView::new(&window, &state, Rc::new(StatusToast::new()));
            window.set_child(Some(&view.page));
            view.width.set(1050);
            view.data.borrow_mut().prefs.rail_visible = true;
            view.render();
            window.present();
            for entry in [&view.search, &view.channel_filter] {
                assert!(entry.grab_focus());
                entry.set_text("jaz");
                entry.set_position(2);
                let focus = gtk::prelude::GtkWindowExt::focus(&window).unwrap();
                let detached = Rc::new(Cell::new(false));
                let flag = detached.clone();
                entry.connect_parent_notify(move |_| flag.set(true));
                view.busy.set(true);
                view.toolbar();
                view.busy.set(false);
                view.render();
                assert!(!detached.get());
                assert_eq!(gtk::prelude::GtkWindowExt::focus(&window), Some(focus));
                assert_eq!(entry.position(), 2);
                for key in [gdk::Key::z, gdk::Key::h, gdk::Key::s] {
                    assert!(crate::keyboard::youtube_control_owns_key(&window, key));
                }
            }
            view.started.set(true);
            let button = view.header.first_child().unwrap();
            view.resize(1051);
            assert_eq!(view.header.first_child(), Some(button.clone()));
            view.resize(1039);
            assert_ne!(view.header.first_child(), Some(button));
            assert!(!view.footer.is_visible());
            window.close();
        });
    }

    #[test]
    #[ignore = "needs a display server"]
    fn youtube_lists_leave_the_screen_with_their_sign_in_and_stay_with_it() {
        on_gtk_thread(|| {
            let dir = tempfile::tempdir().unwrap();
            // Sign-ins that ran out: nothing is asked of YouTube with them.
            let file = |login: &str| {
                let path = dir.path().join(format!("{login}.txt"));
                let line = |name: &str, value: &str| {
                    format!(".youtube.com\tTRUE\t/\tTRUE\t1000\t{name}\t{value}\n")
                };
                std::fs::write(
                    &path,
                    line("SAPISID", "fixture") + &line("LOGIN_INFO", login),
                )
                .unwrap();
                path
            };
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let choose = |path: PathBuf| {
                let mut state = state.borrow_mut();
                state
                    .settings
                    .set_youtube_cookies_source(okp_core::settings::YoutubeCookiesSource::File);
                state.settings.set_youtube_cookies_file(Some(path));
            };
            let one = file("one");
            choose(one.clone());
            let window = gtk::ApplicationWindow::builder().build();
            let view = YoutubeView::new(&window, &state, Rc::new(StatusToast::new()));
            window.set_child(Some(&view.page));
            view.width.set(1050);
            {
                let mut data = view.data.borrow_mut();
                let owner = data.owner_for(&Account::load(Some(one)));
                data.cache.claim(&owner);
                let page = okp_core::youtube_browse::BrowsePage {
                    videos: vec![FeedVideo {
                        video_id: "vidOne00001".into(),
                        title: "Episode".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                };
                data.page(Some(&FeedKey::Subscriptions), &page, true);
            }
            view.started.set(true);
            view.save_cache();
            view.render();
            window.present();
            let saved = view.data.borrow().store.feed_cache_path();
            let on_disk = || holds(&saved, "vidOne00001");
            until("the lists are saved", || on_disk() == Some(true));
            assert_eq!(view.cards.borrow().len(), 1);

            // The same sign-in once more.
            view.account_changed();
            assert_eq!(view.cards.borrow().len(), 0);
            until("the sign-in is known", || view.cards.borrow().len() == 1);
            assert_eq!(on_disk(), Some(true));

            choose(file("two"));
            view.account_changed();
            assert_eq!(view.cards.borrow().len(), 0);
            // What the viewer opens meanwhile does not call the look off.
            view.generation.set(view.generation.get() + 1);
            // They were there until now, so only a write that has gone through ends this.
            until("the lists leave the disk", || on_disk() == Some(false));
            settle_main_loop(25);
            assert_eq!(view.cards.borrow().len(), 0);
            window.close();
        });
    }

    /// Let the main loop turn until `done`. A thread reads and writes the files, and a busy machine
    /// lets it wait.
    fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !done() {
            assert!(
                std::time::Instant::now() < deadline,
                "never happened: {what}"
            );
            settle_main_loop(1);
        }
    }

    /// Whether the saved lists hold `video`. `None` while there is no such file.
    fn holds(saved: &Path, video: &str) -> Option<bool> {
        Some(std::fs::read_to_string(saved).ok()?.contains(video))
    }

    #[test]
    #[ignore = "needs a display server"]
    fn youtube_lists_of_another_channel_leave_the_disk_when_the_new_ones_do_not_come() {
        on_gtk_thread(|| {
            use okp_core::youtube_channel::{AccountChannel, UNKNOWN_CHANNEL, lists_mark};
            let none = || Box::new(|| ()) as Box<dyn FnOnce() + Send>;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("one.txt");
            let line =
                |name: &str| format!(".youtube.com\tTRUE\t/\tTRUE\t4102444800\t{name}\tfixture\n");
            let text = line("SAPISID") + &line("LOGIN_INFO");
            std::fs::write(&path, &text).unwrap();
            let cookies = okp_core::youtube_access::parse_netscape_cookie_text(&text);
            let state = Rc::new(RefCell::new(PlayerState::default()));
            {
                let mut state = state.borrow_mut();
                state
                    .settings
                    .set_youtube_cookies_source(okp_core::settings::YoutubeCookiesSource::File);
                state.settings.set_youtube_cookies_file(Some(path));
            }
            let window = gtk::ApplicationWindow::builder().build();
            let view = YoutubeView::new(&window, &state, Rc::new(StatusToast::new()));
            window.set_child(Some(&view.page));
            view.width.set(1050);
            let other = AccountChannel::parse("1.0.100000000000000000002.lists").unwrap();
            // The viewer stays and the videos cannot be read, or goes on to something else
            // while YouTube is asked for the channel.
            for stays in [true, false] {
                view.channel.forget();
                let mut replies = vec![(model::tests::WEB_PAGE.into(), none())];
                if stays {
                    replies.push(("broken".into(), none()));
                }
                let requests = replies.len();
                let (client, served) = model::tests::site(replies);
                view.client.replace(client);
                {
                    let mut data = view.data.borrow_mut();
                    data.signed = true;
                    data.cache.claim(&lists_mark("", &cookies, Some(&other)));
                    let page = okp_core::youtube_browse::BrowsePage {
                        videos: vec![FeedVideo {
                            video_id: "vidOther001".into(),
                            title: "Episode".into(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    };
                    data.page(Some(&FeedKey::Subscriptions), &page, true);
                }
                view.save_cache();
                view.render();
                let saved = view.data.borrow().store.feed_cache_path();
                let on_disk = || holds(&saved, "vidOther001");
                until("the lists are saved", || on_disk() == Some(true));
                assert_eq!(view.cards.borrow().len(), 1);

                view.fetch(None, None);
                if !stays {
                    view.generation.set(view.generation.get() + 1);
                    view.busy.set(false);
                }
                until("YouTube has answered", || {
                    served.is_finished() && !view.busy.get()
                });
                assert_eq!(served.join().unwrap().len(), requests);
                // They were there until now, so only a write that has gone through ends this.
                until("the lists leave the disk", || on_disk() == Some(false));
                settle_main_loop(25);
                assert_eq!(view.cards.borrow().len(), 0);
            }

            // A group is made of the subscriptions, so it says whose they are as well.
            {
                let mut data = view.data.borrow_mut();
                let unknown = lists_mark("", &cookies, None);
                assert!(unknown.ends_with(UNKNOWN_CHANNEL));
                data.cache.claim(&unknown);
                let page = okp_core::youtube_browse::BrowsePage::default();
                data.page(Some(&FeedKey::Subscriptions), &page, true);
            }
            for (feed, says) in [
                (FeedKind::ForMe, true),
                (FeedKind::Group("news".into()), true),
                (FeedKind::WatchLater, false),
            ] {
                view.data.borrow_mut().feed = feed;
                view.render();
                assert_eq!(view.banner.first_child().is_some(), says);
            }
            window.close();
        });
    }

    #[test]
    #[ignore = "needs a display server"]
    fn youtube_paused_ticks_leave_saved_file_in_place() {
        on_gtk_thread(|| {
            use std::os::unix::fs::MetadataExt;
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let window = gtk::ApplicationWindow::builder().build();
            let view = YoutubeView::new(&window, &state, Rc::new(StatusToast::new()));
            let item = PlaylistItem::Url("https://youtu.be/vidHalf0001".into());
            view.progress(&item, 50., 100., false);
            let path = view.data.borrow().store.user_state_path();
            let file = std::fs::File::open(&path).unwrap();
            view.progress(&item, 50., 100., false);
            assert_eq!(
                file.metadata().unwrap().ino(),
                path.metadata().unwrap().ino()
            );
            window.close();
        });
    }
    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn real_tab_keeps_queue_titles_scroll_and_private_state_across_navigation() {
        on_gtk_thread(|| {
            let current = PlaylistItem::Local(PathBuf::from("film.mkv"));
            let state = Rc::new(RefCell::new(PlayerState {
                current_file: Some(PathBuf::from("film.mkv")),
                playlist: test_playlist(vec![current.clone()], Some(&current), false),
                ..PlayerState::default()
            }));
            let window = gtk::ApplicationWindow::builder()
                .default_width(1050)
                .default_height(640)
                .build();
            let surface = build_empty_surface(&window, state.clone(), Rc::new(StatusToast::new()));
            let view = &surface.youtube;
            let page = okp_core::youtube_browse::BrowsePage {
                videos: (0..18)
                    .map(|i| FeedVideo {
                        video_id: format!("video{i:06}"),
                        title: format!("Episode {i}"),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            };
            view.data
                .borrow_mut()
                .page(Some(&FeedKey::Subscriptions), &page, true);
            window.set_child(Some(surface.widget()));
            window.present();
            surface.top_bar.tab_buttons[1].1.emit_clicked();
            settle_main_loop(25);
            assert_eq!(surface.page.get(), IdlePage::Youtube);
            assert_eq!(view.cards.borrow().len(), 18);
            view.key(gdk::Key::j, None);
            let video = view.cards.borrow()[1].1.clone();
            view.key(gdk::Key::q, None);
            let queued = PlaylistItem::Url(video.watch_url());
            assert_eq!(
                state.borrow().playlist.list().items(),
                [current, queued.clone()]
            );
            assert_eq!(playlist_item_title(&state.borrow(), &queued), video.title);
            assert_eq!(surface.page.get(), IdlePage::Youtube);
            view.key(gdk::Key::l, None);
            assert!(
                view.data
                    .borrow()
                    .manager
                    .state()
                    .is_watch_later(&video.video_id)
            );
            view.key(gdk::Key::z, None);
            assert!(
                !view
                    .data
                    .borrow()
                    .manager
                    .state()
                    .is_watch_later(&video.video_id)
            );
            settle_main_loop(12);
            let adj = view.scroller.vadjustment();
            adj.set_value(402.5);
            settle_main_loop(5);
            let before = adj.value();
            assert!(before > 400.);
            surface.show_welcome();
            settle_main_loop(22);
            surface.show_youtube();
            settle_main_loop(22);
            assert_eq!(adj.value(), before);
            view.progress(&queued, 86., 100., false);
            let store = view.data.borrow().store.clone();
            let saved = store.load_user_state().unwrap();
            assert!(saved.watch_metrics[&video.video_id].completed);
            set_private_session(&mut state.borrow_mut(), true);
            view.progress(&queued, 100., 100., true);
            view.key(gdk::Key::s, None);
            assert_eq!(store.load_user_state().unwrap(), saved);
            assert!(view.cards.borrow().is_empty());
            window.close();
        });
    }

    /// A feed of `videos` and `channels` in the order they were published.
    fn feed(videos: usize, channels: usize) -> okp_core::youtube_browse::BrowsePage {
        okp_core::youtube_browse::BrowsePage {
            videos: (0..videos)
                .map(|i| FeedVideo {
                    video_id: format!("video{i:06}"),
                    title: format!("Episode {i}"),
                    published_unix_estimate: Some(now() - i as i64 * 3600),
                    ..Default::default()
                })
                .collect(),
            channels: (0..channels)
                .map(|i| okp_core::youtube_browse::FeedChannel {
                    channel_id: format!("channel{i}"),
                    name: format!("Channel {i:03}"),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }
    fn channel_buttons(view: &YoutubeView) -> Vec<gtk::Widget> {
        crate::tests::descendants_with_class(view.channel_list.upcast_ref(), "yt-nav")
    }
    fn tiles(view: &YoutubeView) -> Vec<gtk::Box> {
        view.cards.borrow().iter().map(|(t, _)| t.clone()).collect()
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn coming_back_to_youtube_rebuilds_only_the_video_that_was_watched() {
        on_gtk_thread(|| {
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let window = gtk::ApplicationWindow::builder()
                .default_width(1050)
                .default_height(640)
                .build();
            let surface = build_empty_surface(&window, state, Rc::new(StatusToast::new()));
            let view = &surface.youtube;
            {
                let mut data = view.data.borrow_mut();
                data.prefs.sort_mode = SortMode::Newest;
                data.prefs.status_filter = StatusFilter::All;
                let page = feed(30, 90);
                data.page(Some(&FeedKey::Subscriptions), &page, true);
                data.page(None, &page, true);
            }
            window.set_child(Some(surface.widget()));
            window.present();
            surface.show_youtube();
            settle_main_loop(60);
            let (cards, channels) = (tiles(view), channel_buttons(view));
            assert_eq!((cards.len(), channels.len()), (30, 90));

            surface.show_welcome();
            settle_main_loop(20);
            let watched = view.cards.borrow()[2].1.watch_url();
            view.progress(&PlaylistItem::Url(watched), 40., 100., false);
            surface.show_youtube();
            settle_main_loop(20);

            let after = tiles(view);
            assert_eq!(after.len(), 30);
            assert_ne!(after[2], cards[2], "the watched card shows its progress");
            assert!(
                crate::tests::find_descendant::<gtk::ProgressBar>(after[2].upcast_ref()).is_some()
            );
            assert_eq!(after[..2], cards[..2]);
            assert_eq!(after[3..], cards[3..], "the other cards are not rebuilt");
            assert_eq!(channel_buttons(view), channels, "nor is the channel list");
            window.close();
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn history_and_youtube_are_built_before_their_first_visit() {
        on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let files = [("One", 900.0, 3), ("Two", 900.0, 2), ("Three", 900.0, 1)];
            let state = Rc::new(RefCell::new(PlayerState {
                history: crate::tests::history_of(root.path(), "a", &files),
                ..PlayerState::default()
            }));
            let toast = Rc::new(StatusToast::new());
            let window = gtk::ApplicationWindow::builder()
                .default_width(1050)
                .default_height(640)
                .build();
            // The history can be on a sleeping network disk: its check is held here, and the
            // window must not wait for it.
            let window_thread = std::thread::current().id();
            let (release, held) = std::sync::mpsc::channel::<()>();
            let checked_on = Arc::new(std::sync::Mutex::new(None));
            let (thread, held) = (checked_on.clone(), std::sync::Mutex::new(held));
            let look = move |_: &crate::disk_facts::Question| {
                *thread.lock().unwrap() = Some(std::thread::current().id());
                let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(10));
                crate::disk_facts::Fact {
                    available: true,
                    poster: None,
                    title: None,
                }
            };
            let surface = crate::disk_facts::with_look(look, || {
                build_empty_surface(&window, state.clone(), toast.clone())
            });
            let view = &surface.youtube;
            {
                let mut data = view.data.borrow_mut();
                let page = feed(20, 50);
                data.page(Some(&FeedKey::Subscriptions), &page, true);
                data.page(None, &page, true);
            }
            window.set_child(Some(surface.widget()));
            window.present();
            settle_main_loop(20);
            let rows = || {
                crate::tests::descendants_with_class(
                    surface.history_host.upcast_ref(),
                    "okp-history-row",
                )
            };
            view.prepare(1050);
            surface.prepare_history(&window, &state, toast.clone());
            settle_main_loop(20);
            assert!(
                checked_on
                    .lock()
                    .unwrap()
                    .is_some_and(|id| id != window_thread)
            );
            assert!(rows().is_empty(), "no rows before the check is over");
            drop(release);
            settle_main_loop(80);

            assert_eq!(surface.page.get(), IdlePage::Welcome);
            assert!(!view.started.get(), "nothing is requested ahead of a visit");
            let (history, cards, channels) = (rows(), tiles(view), channel_buttons(view));
            assert_eq!((history.len(), cards.len(), channels.len()), (3, 20, 50));

            surface.show_history(&window, state.clone(), toast.clone());
            settle_main_loop(15);
            assert_eq!(rows(), history, "the first visit shows the prepared rows");
            assert!(!surface.history_scrolled.get());
            surface.show_youtube();
            settle_main_loop(20);
            assert_eq!(tiles(view), cards, "and the prepared cards");
            assert_eq!(channel_buttons(view), channels);
            window.close();
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_pressed_card_shows_its_picture_until_the_video_has_one() {
        on_gtk_thread(|| {
            let player = crate::picture_cover::tests::Window::new(true);
            player.pages();
            let film = player.film("film.mkv");
            player.open(&film);
            player.until("the film before", |player| {
                player.plays(&film) && player.shows_film()
            });

            let parent = gtk::ApplicationWindow::builder().build();
            let toast = Rc::new(StatusToast::new());
            let surface = build_empty_surface(&parent, Rc::clone(&player.state), toast);
            surface.set_has_media(true);
            let view = &surface.youtube;
            let picture = "https://i.ytimg.com/vi/video000001/hq720.jpg";
            view.thumbnails
                .keep(picture, crate::picture_cover::tests::green());
            view.open(&FeedVideo {
                video_id: "video000001".into(),
                title: "Episode".into(),
                thumbnail_url: Some(picture.into()),
                ..Default::default()
            });
            player.next_frame();
            assert!(player.shows_green(), "with the next frame");
            assert_eq!(current_media_title(&player.state.borrow()), "Episode");

            let cue = || {
                let playback = Some(PlaybackState::default());
                current_canvas_layers(&player.state, &surface, false, true, playback).cue
            };
            let loading = Some(okp_core::canvas_layers::CanvasCue::Loading);
            assert_eq!(cue(), loading);
            player.answer();
            player.until("the video", |player| {
                // To the end it is that picture, and the viewer is told that the video loads.
                if player.shows_green() {
                    assert!(cue() == loading || player.has_own_picture());
                } else {
                    assert!(player.has_own_picture(), "not the film before");
                }
                player.shows_film()
            });
            assert_eq!(cue(), None);
            parent.destroy();
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn youtube_video_eof_marks_watched_and_refreshes_youtube_tab() {
        on_gtk_thread(|| {
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let toast = Rc::new(StatusToast::new());
            let window = gtk::ApplicationWindow::builder()
                .default_width(1050)
                .default_height(640)
                .build();
            let surface = build_empty_surface(&window, state.clone(), toast.clone());
            let view = &surface.youtube;
            let page = okp_core::youtube_browse::BrowsePage {
                videos: ["video000001", "video000002", "video000003"]
                    .into_iter()
                    .enumerate()
                    .map(|(i, id)| FeedVideo {
                        video_id: id.to_owned(),
                        title: format!("Episode {i}"),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            };
            view.data
                .borrow_mut()
                .page(Some(&FeedKey::Subscriptions), &page, true);
            window.set_child(Some(surface.widget()));
            window.present();
            surface.show_youtube();
            settle_main_loop(15);
            assert_eq!(view.cards.borrow().len(), 3);

            // Simulate playing the first YouTube video from the YouTube tab until EOF,
            // then returning to the idle surface (still on the YouTube tab).
            let url1 = page.videos[0].watch_url();
            let source1 = PlaylistItem::Url(url1.clone());
            {
                let mut s = state.borrow_mut();
                s.current_url = Some(url1.clone());
                s.media_load_state = network_media::MediaLoadState::Playing;
                s.history.prepare(&source1, None, true);
                s.history.dispatched(
                    source1.clone(),
                    true,
                    okp_core::history::HistoryOpenIntent::Explicit,
                );
            }
            history_media_loaded(&state);
            surface.mark_stale();
            surface.set_has_media(true);
            settle_main_loop(5);

            finish_current_progress(&state, None, Some(&url1), Some(120.0));
            clear_loaded_media_state(&state);
            surface.refresh_when_stale(&window, &state, toast.clone());
            surface.set_has_media(false);
            settle_main_loop(10);

            // History persisted the YouTube URL as finished.
            assert!(
                state.borrow().history.search("").iter().any(|entry| {
                    entry.source() == source1
                        && entry.state_kind == okp_core::history_format::HistoryStateKind::Finished
                }),
                "History must mark the YouTube video finished after EOF"
            );
            // YoutubeUserState persisted completed = true.
            let store = view.data.borrow().store.clone();
            let saved = store.load_user_state().unwrap();
            assert!(
                saved
                    .watch_metrics
                    .get("video000001")
                    .is_some_and(|m| m.completed),
                "YoutubeUserState must persist completed=true after EOF"
            );
            // The live YouTube tab (still on default Unwatched filter) must reflect the
            // watched state without requiring a tab switch.
            let visible_ids: Vec<String> = view
                .cards
                .borrow()
                .iter()
                .map(|(_, v)| v.video_id.clone())
                .collect();
            assert!(
                !visible_ids.iter().any(|id| id == "video000001"),
                "Finished YouTube video must leave the Unwatched feed upon return to YouTube tab; still visible: {visible_ids:?}"
            );

            // Also verify EOF while the YouTube tab is already mapped (browsing overlay).
            let url2 = page.videos[1].watch_url();
            let source2 = PlaylistItem::Url(url2.clone());
            {
                let mut s = state.borrow_mut();
                s.current_url = Some(url2.clone());
                s.media_load_state = network_media::MediaLoadState::Playing;
                s.history.prepare(&source2, None, true);
                s.history.dispatched(
                    source2.clone(),
                    true,
                    okp_core::history::HistoryOpenIntent::Explicit,
                );
            }
            history_media_loaded(&state);
            finish_current_progress(&state, None, Some(&url2), Some(90.0));
            clear_loaded_media_state(&state);
            settle_main_loop(5);
            let visible_ids: Vec<String> = view
                .cards
                .borrow()
                .iter()
                .map(|(_, v)| v.video_id.clone())
                .collect();
            assert!(
                !visible_ids.iter().any(|id| id == "video000002"),
                "Finished YouTube video must update immediately while YouTube tab is mapped; still visible: {visible_ids:?}"
            );

            // Stopping in the closing seconds (past the completion mark, no EOF) while the
            // YouTube tab is mapped also leaves the Unwatched list at once (#1419).
            let url3 = page.videos[2].watch_url();
            view.progress(&PlaylistItem::Url(url3.clone()), 50., 100., false);
            settle_main_loop(5);
            assert!(
                view.cards
                    .borrow()
                    .iter()
                    .any(|(_, v)| v.video_id == "video000003")
            );
            view.progress(&PlaylistItem::Url(url3), 92., 100., false);
            settle_main_loop(5);
            let visible_ids: Vec<String> = view
                .cards
                .borrow()
                .iter()
                .map(|(_, v)| v.video_id.clone())
                .collect();
            assert!(
                !visible_ids.iter().any(|id| id == "video000003"),
                "A video watched past the completion mark must leave Unwatched at once; still visible: {visible_ids:?}"
            );

            // Negative control: Private Session must not persist watched state to History
            // or YoutubeUserState on disk.
            let saved_before_private = store.load_user_state().unwrap();
            set_private_session(&mut state.borrow_mut(), true);
            let url3 = page.videos[2].watch_url();
            let source3 = PlaylistItem::Url(url3.clone());
            {
                let mut s = state.borrow_mut();
                s.current_url = Some(url3.clone());
                s.media_load_state = network_media::MediaLoadState::Playing;
                s.history.prepare(&source3, None, true);
                s.history.dispatched(
                    source3.clone(),
                    true,
                    okp_core::history::HistoryOpenIntent::Explicit,
                );
            }
            history_media_loaded(&state);
            finish_current_progress(&state, None, Some(&url3), Some(60.0));
            clear_loaded_media_state(&state);
            assert!(
                !state
                    .borrow()
                    .history
                    .search("")
                    .iter()
                    .any(|entry| entry.source() == source3),
                "Private Session must not persist finished YouTube video in History"
            );
            assert_eq!(
                store.load_user_state().unwrap(),
                saved_before_private,
                "Private Session must not persist watched state in YoutubeUserState"
            );

            window.close();
        });
    }
}
