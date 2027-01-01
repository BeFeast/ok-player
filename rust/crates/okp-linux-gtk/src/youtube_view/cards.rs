use super::*;

pub(super) fn duration(s: u32) -> String {
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}
fn reason(card: &RankedVideo) -> String {
    card.label()
}

/// The buttons under a video, in their order. To change the row, change this line: an action that is
/// not in it is at the top of the card's «⋯» menu.
const ROW: &[Action] = &[
    Action::Play,
    Action::More,
    Action::Less,
    Action::Star,
    Action::Hide,
];
/// Everything that can be done with one video, in the order of the menu.
const VIDEO_ACTIONS: &[Action] = &[
    Action::Play,
    Action::Queue,
    Action::Later,
    Action::Viewed,
    Action::More,
    Action::Less,
    Action::Star,
    Action::Hide,
];

/// How an action looks for one video: as a button of the row, or as a line of the menu.
struct Control {
    icon: &'static str,
    name: &'static str,
    tip: &'static str,
    key: &'static str,
    active: bool,
}
impl Control {
    fn of(action: Action, v: &FeedVideo, state: &YoutubeUserState) -> Self {
        let taste = state
            .taste(&TasteTarget::Video(v.video_id.clone()))
            .map(|s| s.polarity);
        let (icon, name, tip, key, active) = match action {
            Action::Queue => (
                "okp-list-add-symbolic",
                "Add to Up Next",
                "Add to Up Next  Q",
                "Q",
                false,
            ),
            Action::Later => {
                let on = state.is_watch_later(&v.video_id);
                let name = if on {
                    "Remove from Watch Later"
                } else {
                    "Watch Later"
                };
                (
                    "okp-document-open-recent-symbolic",
                    name,
                    "Watch Later  L",
                    "L",
                    on,
                )
            }
            Action::Viewed => {
                let on = watch_status(v, state) == WatchStatus::Viewed;
                let name = if on { "Mark unviewed" } else { "Mark viewed" };
                ("okp-object-select-symbolic", name, "Viewed  M", "M", on)
            }
            Action::More => (
                "okp-thumbs-up-symbolic",
                "Like",
                "Like: more like this  +",
                "+",
                taste == Some(TastePolarity::More),
            ),
            Action::Less => (
                "okp-thumbs-down-symbolic",
                "Dislike",
                "Dislike: less like this  −",
                "−",
                taste == Some(TastePolarity::Less),
            ),
            Action::Star => {
                let on = state.is_favorite(&v.video_id);
                let (icon, name) = if on {
                    ("okp-starred-symbolic", "Remove from Favorites")
                } else {
                    ("okp-non-starred-symbolic", "Favorite")
                };
                (icon, name, "Favorite  S", "S", on)
            }
            Action::Hide => (
                "okp-view-conceal-symbolic",
                "Hide video",
                "Hide  H",
                "H",
                false,
            ),
            _ => (
                "okp-media-playback-start-symbolic",
                "Play",
                "Play  Enter",
                "Enter",
                false,
            ),
        };
        Self {
            icon,
            name,
            tip,
            key,
            active,
        }
    }
}

/// Cards built at once, when nothing says how many are needed: more than a tall window shows.
const FIRST_CARDS: usize = 12;
/// Cards added in one turn of the main loop while the rest of the feed is filled in.
const CARD_STEP: usize = 2;
/// Everything one card draws. A card whose look did not change keeps its widgets.
#[derive(Clone, PartialEq)]
pub(super) struct CardLook {
    item: FeedVideo,
    status: WatchStatus,
    reason: Option<String>,
    later: bool,
    starred: bool,
    taste: Option<TastePolarity>,
    channel: Option<(String, bool, bool)>,
}
impl CardLook {
    fn of(card: &RankedVideo, m: &Model) -> Self {
        let v = &card.item;
        let state = m.manager.state();
        Self {
            item: v.clone(),
            status: card.status,
            reason: show_reason(m).then(|| reason(card)),
            later: state.is_watch_later(&v.video_id),
            starred: state.is_favorite(&v.video_id),
            taste: state
                .taste(&TasteTarget::Video(v.video_id.clone()))
                .map(|s| s.polarity),
            channel: v.channel_id.as_ref().map(|id| {
                let name = v.channel_name.clone().unwrap_or_else(|| m.channel_name(id));
                let pinned = state.channel(id).is_some_and(|p| p.pinned_favorite);
                (name, pinned, state.is_muted(id))
            }),
        }
    }
}

/// What decides the shape of the feed around its cards.
#[derive(Clone, PartialEq)]
pub(super) struct FeedShape {
    feed: FeedKind,
    pane_width: i32,
    grid: bool,
    writable: bool,
    total: usize,
    /// Cards of the main list and of «Live & Premieres» that this page shows.
    shown: (usize, usize),
}

/// A feed page: what it shows, and how much of it has widgets already.
pub(super) struct BuiltFeed {
    shape: FeedShape,
    looks: Vec<CardLook>,
    ranked: Vec<RankedVideo>,
    layouts: [Option<gtk::Grid>; 2],
    /// «Show more» or «Load more».
    end: RefCell<Option<gtk::Button>>,
    serial: u64,
}

impl BuiltFeed {
    /// The grid, column and row of the card at `index`.
    fn place(&self, index: usize) -> Option<(gtk::Grid, i32, i32)> {
        let cols = self.shape.columns();
        let (layout, i) = if index < self.shape.shown.0 {
            (&self.layouts[0], index)
        } else {
            (&self.layouts[1], index - self.shape.shown.0)
        };
        Some((layout.clone()?, i as i32 % cols, i as i32 / cols))
    }
}
impl FeedShape {
    fn columns(&self) -> i32 {
        if self.grid {
            grid_columns(self.pane_width)
        } else {
            1
        }
    }
}

impl YoutubeView {
    pub(super) fn render_feed(self: &Rc<Self>) {
        self.render_shelf();
        let m = self.data.borrow();
        let text = self.search.text();
        let result = m.query(m.feed.clone(), (!text.is_empty()).then(|| text.into()));
        let total = result.items.len() + result.live.len();
        let limit = self.limit.get();
        let main = result.items.len().min(limit);
        let shape = FeedShape {
            feed: m.feed.clone(),
            pane_width: self.pane_width(),
            grid: m.prefs.view_mode == ViewMode::Grid,
            writable: m.writable(),
            total,
            shown: (main, result.live.len().min(limit - main)),
        };
        let ranked: Vec<RankedVideo> = result
            .items
            .into_iter()
            .take(shape.shown.0)
            .chain(result.live.into_iter().take(shape.shown.1))
            .collect();
        let looks: Vec<CardLook> = ranked.iter().map(|card| CardLook::of(card, &m)).collect();
        if self.update_cards(&shape, &looks, &ranked, &m) {
            return;
        }
        let anchor = self
            .cards
            .borrow()
            .get(self.cursor.borrow().index)
            .map(|(_, v)| v.video_id.clone());
        // Everything down to the bottom of the viewport is there at once, the rest follows.
        let adj = self.scroller.vadjustment();
        let built = self.cards.borrow().len();
        let reach = if self.cursor.borrow().scroll > 0. && adj.upper() > 0. {
            let bottom = (self.cursor.borrow().scroll + adj.page_size()) / adj.upper();
            (built as f64 * bottom).ceil() as usize + 2 * shape.columns() as usize
        } else {
            0
        };
        self.thumbnails.reset_targets();
        self.want_shelf_pictures();
        self.cards.borrow_mut().clear();
        clear(&self.feed);
        if total == 0 {
            self.feed.append(&self.empty_feed(&m));
        }
        let mut layouts = [None, None];
        for (slot, (section, count)) in layouts
            .iter_mut()
            .zip([("", shape.shown.0), ("Live & Premieres", shape.shown.1)])
        {
            if count == 0 {
                continue;
            }
            if !section.is_empty() {
                self.feed.append(&label(section, "yt-title"));
            }
            let layout = gtk::Grid::builder()
                .column_homogeneous(true)
                .column_spacing(12)
                .row_spacing(10)
                .hexpand(true)
                .build();
            self.feed.append(&layout);
            let cols = shape.columns();
            if shape.grid && count < cols as usize {
                layout.attach(&row(0), cols - 1, 0, 1, 1);
            }
            *slot = Some(layout);
        }
        let index = anchor
            .and_then(|id| ranked.iter().position(|card| card.item.video_id == id))
            .unwrap_or(self.cursor.borrow().index);
        {
            let mut cursor = self.cursor.borrow_mut();
            cursor.index = index;
            cursor.step(0, ranked.len());
        }
        let first = if self.started.get() {
            FIRST_CARDS.max(reach).max(self.cursor.borrow().index + 1)
        } else {
            1
        };
        let serial = self.built.borrow().as_ref().map_or(0, |b| b.serial) + 1;
        self.built.replace(Some(BuiltFeed {
            shape,
            looks,
            ranked,
            layouts,
            end: RefCell::default(),
            serial,
        }));
        self.add_cards(first, &m);
        self.restore();
        if !self.feed_is_complete() {
            let weak = Rc::downgrade(self);
            glib::timeout_add_local_once(FILL_DELAY, move || {
                glib::idle_add_local(move || {
                    let Some(v) = weak.upgrade() else {
                        return glib::ControlFlow::Break;
                    };
                    if v.built.borrow().as_ref().map(|b| b.serial) != Some(serial)
                        || v.feed_is_complete()
                    {
                        return glib::ControlFlow::Break;
                    }
                    let step = if v.page.is_mapped() { CARD_STEP } else { 1 };
                    v.add_cards(step, &v.data.borrow());
                    if v.feed_is_complete() {
                        v.thumbnails.pump(&v.scroller);
                        if !v.started.get() {
                            crate::history_view::lay_out_ahead(&v.page, v.width.get());
                        }
                    }
                    glib::ControlFlow::Continue
                });
            });
        }
    }
    fn feed_is_complete(&self) -> bool {
        self.built
            .borrow()
            .as_ref()
            .is_none_or(|b| self.cards.borrow().len() >= b.ranked.len())
    }
    /// Give every card its widgets now: a key may move past the cards built so far.
    pub(super) fn complete_feed(self: &Rc<Self>) {
        if !self.feed_is_complete() {
            self.add_cards(usize::MAX, &self.data.borrow());
        }
    }
    /// The page is opened while it is still being prepared: what the window shows comes first.
    pub(super) fn complete_first_screen(self: &Rc<Self>) {
        let cards = self.cards.borrow().len();
        if cards < FIRST_CARDS && !self.feed_is_complete() {
            self.add_cards(FIRST_CARDS - cards, &self.data.borrow());
        }
        self.complete_first_channels();
    }
    /// The next `count` cards, and what follows the last one.
    fn add_cards(self: &Rc<Self>, count: usize, m: &Model) {
        let built = self.built.borrow();
        let Some(built) = built.as_ref() else {
            return;
        };
        let start = self.cards.borrow().len();
        let end = start.saturating_add(count).min(built.ranked.len());
        let cursor = self.cursor.borrow().index;
        for index in start..end {
            let card = &built.ranked[index];
            let tile = self.card(card, index, m, built.shape.grid);
            selected(&tile, index == cursor);
            if let Some((layout, column, line)) = built.place(index) {
                layout.attach(&tile, column, line, 1, 1);
                if !self.page.is_mapped() {
                    // Off screen: styles and sizes are ready before the page is shown.
                    tile.measure(gtk::Orientation::Horizontal, -1);
                }
            }
            self.cards.borrow_mut().push((tile, card.item.clone()));
        }
        if end == built.ranked.len() {
            self.feed_end(built, m);
        }
    }
    /// The same videos in the same places: only the cards that look different are replaced.
    /// The time watched changes every few seconds of a playing video, the feed does not.
    fn update_cards(
        self: &Rc<Self>,
        shape: &FeedShape,
        looks: &[CardLook],
        ranked: &[RankedVideo],
        m: &Model,
    ) -> bool {
        let mut built = self.built.borrow_mut();
        let Some(built) = built.as_mut() else {
            return false;
        };
        // `reset` drops the cards of a page it is about to replace.
        if built.shape != *shape
            || shape.total == 0
            || self.cards.borrow().is_empty()
            || !built
                .looks
                .iter()
                .map(|look| &look.item.video_id)
                .eq(looks.iter().map(|look| &look.item.video_id))
        {
            return false;
        }
        let cursor = self.cursor.borrow().index;
        let mut changed = false;
        for (index, look) in looks.iter().enumerate() {
            if built.looks[index] == *look {
                continue;
            }
            let Some(old) = self.cards.borrow().get(index).map(|(tile, _)| tile.clone()) else {
                continue; // built later, from the new look
            };
            let Some((layout, column, line)) = built.place(index) else {
                continue;
            };
            let tile = self.card(&ranked[index], index, m, shape.grid);
            selected(&tile, index == cursor);
            layout.remove(&old);
            layout.attach(&tile, column, line, 1, 1);
            self.cards.borrow_mut()[index] = (tile, look.item.clone());
            changed = true;
        }
        built.looks = looks.to_vec();
        built.ranked = ranked.to_vec();
        if self.cards.borrow().len() == built.ranked.len() {
            self.feed_end(built, m);
        }
        self.thumbnails.retry_failed();
        if changed {
            self.restore();
        } else {
            self.thumbnails.pump(&self.scroller);
        }
        true
    }
    fn empty_feed(&self, m: &Model) -> gtk::Box {
        let empty = column(6);
        empty.add_css_class("yt-empty");
        let (title, hint) = if self.busy.get() {
            ("Loading videos…", "")
        } else if !m.signed && matches!(m.feed, FeedKind::ForMe | FeedKind::AllSubscriptions) {
            ("Discover videos", "Enter a topic above to search YouTube.")
        } else if matches!(m.feed, FeedKind::Group(_)) {
            (
                "No matching videos",
                "Assign channels from a video’s ⋯ menu.",
            )
        } else {
            (
                "No matching videos",
                "Try another filter or refresh the feed.",
            )
        };
        for (s, class) in [(title, "yt-title"), (hint, "yt-note")] {
            let l = label(s, class);
            l.set_halign(gtk::Align::Center);
            l.set_wrap(true);
            empty.append(&l);
        }
        empty
    }
    /// «Show more» or «Load more» under the last card.
    fn feed_end(self: &Rc<Self>, built: &BuiltFeed, m: &Model) {
        if let Some(old) = built.end.take() {
            self.feed.remove(&old);
        }
        let shape = &built.shape;
        let button = if shape.total > shape.shown.0 + shape.shown.1 {
            self.action("Show more", "", |v| {
                v.limit.set(v.limit.get() + BATCH);
                v.render_feed();
            })
        } else if let Some(key) = m.key()
            && let Some(token) = m
                .cache
                .feed(&key)
                .and_then(|feed| feed.continuation.clone())
        {
            let b = self.action("Load more", "", move |v| {
                v.limit.set(v.limit.get() + BATCH);
                v.fetch(Some(key.clone()), Some(token.clone()));
            });
            b.set_sensitive(!self.busy.get());
            b
        } else {
            return;
        };
        self.feed.append(&button);
        built.end.replace(Some(button));
    }
    pub(super) fn highlight(&self, reveal: bool) {
        let index = self.cursor.borrow().index;
        for (i, (tile, _)) in self.cards.borrow().iter().enumerate() {
            selected(tile, index == i);
            if index == i
                && reveal
                && let Some(content) = self.feed.parent()
                && let Some(rect) = tile.compute_bounds(&content)
            {
                let adj = self.scroller.vadjustment();
                adj.clamp_page(
                    f64::from(rect.y()),
                    f64::from(rect.y() + rect.height()) + 20.,
                );
            }
        }
    }
    fn thumb(self: &Rc<Self>, card: &RankedVideo, later: bool, grid: bool) -> gtk::AspectFrame {
        let v = &card.item;
        let frame = gtk::AspectFrame::new(0.5, 0.5, 16. / 9., false);
        frame.set_valign(gtk::Align::Center);
        if grid {
            frame.set_hexpand(true);
            let cols = grid_columns(self.pane_width());
            let width = (self.pane_width() - 36 - 12 * (cols - 1)) / cols - 22;
            frame.set_height_request((width * 9 + 8) / 16);
        } else {
            frame.set_size_request(160, 90);
            frame.set_hexpand(false);
        }
        let overlay = gtk::Overlay::new();
        overlay.add_css_class("yt-thumb");
        overlay.set_overflow(gtk::Overflow::Hidden);
        let fallback = gtk::Image::from_icon_name("okp-media-playback-start-symbolic");
        fallback.set_pixel_size(22);
        overlay.set_child(Some(&fallback));
        let picture = gtk::Picture::new();
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Cover);
        overlay.add_overlay(&picture);
        if let Some(url) = &v.thumbnail_url {
            self.thumbnails.request(&picture, url);
        }
        let badge = |text: &str, align| {
            let l = label(text, "yt-badge");
            l.set_halign(align);
            l.set_valign(gtk::Align::End);
            overlay.add_overlay(&l);
        };
        if let Some(s) = v.duration_seconds {
            badge(&duration(s), gtk::Align::End);
        }
        if v.is_live {
            badge("LIVE", gtk::Align::Start);
        } else if v.is_upcoming_premiere {
            badge("PREMIERE", gtk::Align::Start);
        } else if v.is_short {
            badge("SHORT", gtk::Align::Start);
        }
        // The row has no button that shows these two.
        let marks = [
            (card.status == WatchStatus::Viewed, "VIEWED"),
            (later, "LATER"),
        ];
        let marks: Vec<_> = marks.iter().filter(|it| it.0).map(|it| it.1).collect();
        if !marks.is_empty() {
            let l = label(&marks.join(" · "), "yt-badge");
            l.set_halign(gtk::Align::Start);
            l.set_valign(gtk::Align::Start);
            overlay.add_overlay(&l);
        }
        if let WatchStatus::InProgress { percent } = card.status {
            let progress = gtk::ProgressBar::new();
            progress.set_fraction(f64::from(percent.min(100)) / 100.);
            progress.set_valign(gtk::Align::End);
            overlay.add_overlay(&progress);
        }
        frame.set_child(Some(&overlay));
        frame
    }
    fn card(self: &Rc<Self>, card: &RankedVideo, index: usize, m: &Model, grid: bool) -> gtk::Box {
        let v = &card.item;
        let state = m.manager.state();
        let narrow = self.pane_width() < 580;
        let stacked = grid || narrow;
        let tile = if stacked { column(8) } else { row(14) };
        tile.add_css_class("yt-card");
        tile.set_cursor_from_name(Some("pointer"));
        tile.set_hexpand(true);
        let click = gtk::GestureClick::new();
        click.set_button(1);
        let weak = Rc::downgrade(self);
        click.connect_released(move |gesture, n, x, y| {
            let Some(widget) = gesture.widget() else {
                return;
            };
            if n != 1 {
                return;
            }
            let mut target = widget.pick(x, y, gtk::PickFlags::DEFAULT);
            while let Some(w) = target {
                if w.is::<gtk::Button>() || w.is::<gtk::MenuButton>() {
                    return;
                }
                if w == widget {
                    break;
                }
                target = w.parent();
            }
            if let Some(view) = weak.upgrade() {
                view.cursor.borrow_mut().index = index;
                view.highlight(false);
                view.dispatch(Action::Play);
            }
        });
        tile.add_controller(click);
        let top = if narrow && !grid {
            let top = row(10);
            tile.append(&top);
            top
        } else {
            tile.clone()
        };
        let thumb = self.thumb(card, state.is_watch_later(&v.video_id), grid);
        if !grid {
            let holder = column(0);
            holder.set_valign(gtk::Align::Center);
            holder.append(&thumb);
            top.append(&holder);
        } else {
            top.append(&thumb);
        }
        let meta = column(4);
        if grid {
            meta.set_vexpand(true);
        }
        meta.set_hexpand(true);
        meta.set_valign(if grid {
            gtk::Align::Start
        } else {
            gtk::Align::Center
        });
        top.append(&meta);
        let title = label(&v.title, "yt-title");
        clip(&title);
        title.set_wrap(true);
        title.set_wrap_mode(pango::WrapMode::WordChar);
        title.set_lines(2);
        let attributes = pango::AttrList::new();
        attributes.insert(pango::AttrInt::new_insert_hyphens(false));
        title.set_attributes(Some(&attributes));
        title.set_tooltip_text(Some(&v.title));
        meta.append(&title);
        let info = row(6);
        if let Some(id) = v.channel_id.clone() {
            let name = v.channel_name.as_deref().unwrap_or("Channel");
            let b = self.action("", name, move |view| {
                view.navigate(FeedKind::Channel(id.clone()))
            });
            let l = label(name, "yt-byline");
            l.set_max_width_chars(if grid { 20 } else { 30 });
            l.set_ellipsize(pango::EllipsizeMode::End);
            b.set_child(Some(&l));
            b.add_css_class("yt-channel");
            b.set_halign(gtk::Align::Start);
            info.append(&b);
        }
        let details = [v.published_text.as_deref(), v.view_count_text.as_deref()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("  ·  ");
        let detail = label(&details, "yt-note");
        clip(&detail);
        if !stacked {
            detail.set_hexpand(false);
            detail.set_max_width_chars(38);
        }
        detail.set_tooltip_text(Some(&details));
        if narrow && !grid {
            meta.append(&info);
            meta.append(&detail);
        } else {
            info.append(&detail);
            meta.append(&info);
        }
        if show_reason(m) {
            let why = reason(card);
            let compact;
            let display = if narrow && !grid {
                compact = why.split(" · ").take(2).collect::<Vec<_>>().join(" · ");
                &compact
            } else {
                &why
            };
            let l = label(display, "yt-why");
            l.set_tooltip_text(Some(&why));
            l.set_ellipsize(pango::EllipsizeMode::End);
            l.set_halign(gtk::Align::Start);
            if stacked || self.pane_width() < 850 {
                meta.append(&l);
            } else {
                info.append(&l);
            }
        }
        let actions = row(4);
        actions.add_css_class("yt-actions");
        if stacked {
            tile.append(&actions);
        } else {
            meta.append(&actions);
        }
        let compact = stacked || self.pane_width() < 770;
        for &action in ROW {
            let control = Control::of(action, v, state);
            let run = move |view: &Rc<Self>| view.run(action, index);
            let b = if action == Action::Play {
                let text = if compact { "▶" } else { "▶  Play" };
                let b = self.action(text, control.tip, run);
                b.add_css_class("yt-play");
                b
            } else {
                let b = self.action("", control.tip, run);
                b.set_child(Some(&gtk::Image::from_icon_name(control.icon)));
                b
            };
            b.update_property(&[gtk::accessible::Property::Label(control.name)]);
            if action == Action::Hide {
                // Not where a hand that goes for its neighbours lands.
                b.add_css_class("yt-apart");
            }
            b.set_sensitive(m.writable() || matches!(action, Action::Play | Action::Queue));
            selected(&b, control.active);
            actions.append(&b);
        }
        // Its popover is built when it opens: a feed page has dozens of these buttons.
        let more = gtk::MenuButton::new();
        more.set_has_frame(false);
        more.set_child(Some(&gtk::Image::from_icon_name("okp-view-more-symbolic")));
        more.set_always_show_arrow(false);
        more.add_css_class("yt-menu");
        more.set_tooltip_text(Some("Video and channel options"));
        more.set_valign(gtk::Align::Center);
        let weak = Rc::downgrade(self);
        let video = v.clone();
        more.set_create_popup_func(move |more| {
            if let Some(view) = weak.upgrade() {
                let body = menu_body(more);
                clear(&body);
                view.card_menu(&body, &video, index);
            }
        });
        actions.append(&more);
        let secondary = gtk::GestureClick::new();
        secondary.set_button(gdk::BUTTON_SECONDARY);
        let menu = more.downgrade();
        secondary.connect_pressed(move |_, _, _, _| {
            if let Some(menu) = menu.upgrade() {
                menu.popup();
            }
        });
        tile.add_controller(secondary);
        tile
    }
    fn run(self: &Rc<Self>, action: Action, index: usize) {
        self.cursor.borrow_mut().index = index;
        self.highlight(false);
        self.dispatch(action);
    }
    fn send_to_scribe(&self, video: &FeedVideo) {
        let Some(player) = self.player.upgrade() else {
            return;
        };
        send_video_to_scribe(
            &self.window,
            &player,
            &self.toast,
            ScribeVideo {
                page: video.watch_url(),
                title: video.title.clone(),
                duration: video.duration_seconds.map(f64::from),
            },
            true,
        );
    }
    fn card_menu(self: &Rc<Self>, body: &gtk::Box, v: &FeedVideo, index: usize) {
        let m = self.data.borrow();
        let state = m.manager.state();
        for &action in VIDEO_ACTIONS.iter().filter(|it| !ROW.contains(it)) {
            let control = Control::of(action, v, state);
            let b = self.action(control.name, control.key, move |v| v.run(action, index));
            b.set_sensitive(m.writable() || matches!(action, Action::Play | Action::Queue));
            selected(&b, control.active);
            body.append(&b);
        }
        let video = v.clone();
        let scribe = self.action("Send to Scribe…", "", move |view| {
            view.send_to_scribe(&video)
        });
        let private = self
            .player
            .upgrade()
            .is_some_and(|player| player.borrow().private_session);
        scribe.set_sensitive(
            !private
                && v.duration_seconds.is_some()
                && !(v.is_live || v.is_upcoming_premiere || v.is_members_only),
        );
        scribe.set_tooltip_text(Some(if private {
            "Nothing is sent to Scribe in a private session"
        } else {
            "Transcribe this video with your Scribe server"
        }));
        body.append(&scribe);
        if let Some(id) = v.channel_id.clone() {
            let name = v
                .channel_name
                .clone()
                .unwrap_or_else(|| m.channel_name(&id));
            let assign_id = id.clone();
            let assign_name = name.clone();
            let assign = self.action("Assign channel to group…", "", move |v| {
                v.assign(assign_id.clone(), assign_name.clone())
            });
            assign.set_sensitive(m.writable());
            body.append(&assign);
            let pinned = state.channel(&id).is_some_and(|p| p.pinned_favorite);
            let muted = state.is_muted(&id);
            for (title, action) in [
                (
                    if pinned {
                        "Unpin channel"
                    } else {
                        "Pin channel"
                    },
                    TriageAction::PinChannel {
                        channel_id: id.clone(),
                        name: name.clone(),
                        pinned: !pinned,
                    },
                ),
                (
                    if muted {
                        "Show channel"
                    } else {
                        "Hide channel"
                    },
                    TriageAction::MuteChannel {
                        channel_id: id.clone(),
                        name,
                        muted: !muted,
                    },
                ),
            ] {
                let b = self.action(title, "", move |v| v.apply(action.clone()));
                b.set_sensitive(m.writable());
                body.append(&b);
            }
            body.append(&self.action("Open channel videos", "", move |v| {
                v.navigate(FeedKind::Channel(id.clone()))
            }));
        }
        let keyword = self.action("Hide keyword…", "", Self::keyword);
        keyword.set_sensitive(m.writable());
        body.append(&keyword);
        let url = v.watch_url();
        body.append(&self.action("Copy link", "", move |v| {
            v.page.clipboard().set_text(&url);
            v.toast.show("Link copied");
        }));
    }
}

fn show_reason(m: &Model) -> bool {
    m.prefs.sort_mode == SortMode::ForMe || m.feed == FeedKind::ForMe
}

pub(super) fn grid_columns(width: i32) -> i32 {
    ((width - 24) / 318).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "needs a display server"]
    fn a_card_sends_its_video_to_scribe_without_playing_it() {
        crate::tests::on_gtk_thread(|| {
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let window = gtk::ApplicationWindow::builder().build();
            let view = YoutubeView::new(&window, &state, Rc::new(StatusToast::new()));
            let scribe = |video: &FeedVideo| {
                let body = column(0);
                view.card_menu(&body, video, 0);
                line(&body, "Send to Scribe…").expect("the menu sends it")
            };
            let video = FeedVideo {
                video_id: "dQw4w9WgXcQ".to_owned(),
                title: "A talk".to_owned(),
                duration_seconds: Some(212),
                ..FeedVideo::default()
            };
            for refused in [
                FeedVideo {
                    is_live: true,
                    ..video.clone()
                },
                FeedVideo {
                    is_members_only: true,
                    ..video.clone()
                },
                FeedVideo {
                    duration_seconds: None,
                    ..video.clone()
                },
            ] {
                assert!(!scribe(&refused).is_sensitive());
            }
            let asked = || {
                gtk::Window::list_toplevels()
                    .into_iter()
                    .filter_map(|window| window.downcast::<gtk::Window>().ok())
                    .filter(|window| window.title().as_deref() == Some("Send to Scribe"))
                    .count()
            };
            let before = asked();
            scribe(&video).emit_clicked();
            assert_eq!(asked(), before + 1, "the first send asks for the server");
            assert!(
                state.borrow().current_url.is_none(),
                "nothing starts to play"
            );
            set_private_session(&mut state.borrow_mut(), true);
            assert!(!scribe(&video).is_sensitive());
            window.destroy();
        });
    }
    fn line(body: &gtk::Box, text: &str) -> Option<gtk::Button> {
        let lines = std::iter::successors(body.first_child(), |it| it.next_sibling());
        lines
            .filter_map(|it| it.downcast::<gtk::Button>().ok())
            .find(|it| it.label().as_deref() == Some(text))
    }

    /// The YouTube page `width` wide with two videos on it.
    fn with_two_videos(
        width: i32,
        test: impl FnOnce(&Rc<YoutubeView>, &StatusToast) + Send + 'static,
    ) {
        crate::tests::on_gtk_thread(move || {
            crate::install_css();
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let window = gtk::ApplicationWindow::builder()
                .default_width(width)
                .default_height(640)
                .build();
            let toast = Rc::new(StatusToast::new());
            let surface = build_empty_surface(&window, state, Rc::clone(&toast));
            let view = &surface.youtube;
            let videos = (0..2).map(|i| FeedVideo {
                video_id: format!("video{i:06}"),
                title: format!("Episode {i}"),
                ..FeedVideo::default()
            });
            let page = okp_core::youtube_browse::BrowsePage {
                videos: videos.collect(),
                ..Default::default()
            };
            {
                let mut data = view.data.borrow_mut();
                data.prefs.status_filter = StatusFilter::All;
                // A video stays in its place, whatever is done with it.
                data.prefs.sort_mode = SortMode::Newest;
                data.page(Some(&FeedKey::Subscriptions), &page, true);
            }
            let overlay = gtk::Overlay::new();
            overlay.set_child(Some(surface.widget()));
            overlay.add_overlay(toast.widget());
            window.set_child(Some(&overlay));
            window.present();
            surface.show_youtube();
            crate::tests::settle_main_loop(40);
            test(view, &toast);
            window.close();
        });
    }
    /// The buttons of the first card's row, by what a screen reader and the pointer are told.
    fn buttons_of(view: &YoutubeView) -> Vec<gtk::Widget> {
        let tile = view.cards.borrow()[0].0.clone();
        let rows = crate::tests::descendants_with_class(tile.upcast_ref(), "yt-actions");
        std::iter::successors(rows[0].first_child(), |it| it.next_sibling()).collect()
    }
    fn press(view: &YoutubeView, tip: &str) {
        let button = buttons_of(view)
            .into_iter()
            .find(|it| it.tooltip_text().is_some_and(|it| it.starts_with(tip)));
        let button = button.and_downcast::<gtk::Button>();
        button.expect("it is in the row").emit_clicked();
        crate::tests::settle_main_loop(10);
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn the_row_of_a_video_is_short_and_the_menu_has_the_rest() {
        with_two_videos(1050, |view, _| {
            let tips: Vec<_> = buttons_of(view)
                .iter()
                .map(|it| it.tooltip_text().unwrap().to_string())
                .collect();
            let first_words: Vec<_> = tips
                .iter()
                .map(|it| it.split([' ', ':']).next().unwrap())
                .collect();
            assert_eq!(
                first_words,
                ["Play", "Like", "Dislike", "Favorite", "Hide", "Video"]
            );
            let video = view.cards.borrow()[0].1.clone();
            let menu = || {
                let body = column(0);
                view.card_menu(&body, &video, 0);
                body
            };
            for name in ["Add to Up Next", "Watch Later", "Mark viewed"] {
                assert!(line(&menu(), name).is_some(), "{name}");
            }
            line(&menu(), "Watch Later").unwrap().emit_clicked();
            line(&menu(), "Mark viewed").unwrap().emit_clicked();
            crate::tests::settle_main_loop(10);
            {
                let data = view.data.borrow();
                let state = data.manager.state();
                assert!(state.is_watch_later(&video.video_id));
                assert_eq!(watch_status(&video, state), WatchStatus::Viewed);
            }
            assert!(line(&menu(), "Remove from Watch Later").is_some());
            assert!(line(&menu(), "Mark unviewed").is_some());
            // The row has no button that could show it, so the picture does.
            let tile = view.cards.borrow()[0].0.clone();
            let badges = crate::tests::descendants_with_class(tile.upcast_ref(), "yt-badge");
            let badges: Vec<_> = badges
                .into_iter()
                .map(|it| it.downcast::<gtk::Label>().unwrap().text().to_string())
                .collect();
            assert_eq!(badges, ["VIEWED · LATER"]);
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_video_that_was_hidden_comes_back_with_undo_on_the_message() {
        with_two_videos(1050, |view, toast| {
            let video = view.cards.borrow()[0].1.video_id.clone();
            let shown = || {
                let cards = view.cards.borrow();
                cards.iter().any(|(_, it)| it.video_id == video)
            };
            press(view, "Hide");
            assert!(!shown());
            assert!(toast.action.is_visible());
            assert!(!toast.action.has_focus(), "Enter does not bring it back");
            toast.action.emit_clicked();
            crate::tests::settle_main_loop(10);
            assert!(shown());
            assert!(!toast.action.is_visible());
            // Another message has no button of the one before.
            press(view, "Hide");
            press(view, "Like");
            assert!(!toast.action.is_visible());
        });
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn the_row_stays_on_one_line_in_a_narrow_window() {
        with_two_videos(480, |view, _| {
            let buttons = buttons_of(view);
            let row = buttons[0].parent().unwrap();
            let places: Vec<_> = buttons
                .iter()
                .map(|it| it.compute_bounds(&row).unwrap())
                .collect();
            let middle = |it: &gtk::graphene::Rect| it.y() + it.height() / 2.;
            for (place, next) in places.iter().zip(&places[1..]) {
                assert!((middle(place) - middle(next)).abs() < 1.);
                assert!(place.x() + place.width() <= next.x());
            }
            let last = places.last().unwrap();
            assert!(last.x() + last.width() <= row.width() as f32);
            let gap = |i: usize| places[i].x() - places[i - 1].x() - places[i - 1].width();
            assert!(gap(4) > gap(3) + 8., "Hide stands apart");
        });
    }

    #[test]
    fn reason_pill_shows_the_rankers_two_leading_explanations() {
        let card = RankedVideo {
            item: FeedVideo::default(),
            score: 81,
            status: WatchStatus::Unwatched,
            reasons: vec![
                RankReason::ChannelCompletion {
                    completed: 4,
                    watched: 5,
                    points: 16,
                },
                RankReason::GroupBoost {
                    group: "News".into(),
                    points: 8,
                },
                RankReason::Rewatch { points: 6 },
            ],
        };
        assert_eq!(reason(&card), "For Me 81 · Watched 4/5 · News ↑");
        assert_eq!(grid_columns(440), 1);
        assert_eq!(grid_columns(1060), 3);
    }
}
