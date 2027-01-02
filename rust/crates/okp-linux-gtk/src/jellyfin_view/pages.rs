//! How the pages of the Library are laid out: the libraries on the left, the shelves of the open one,
//! and the chosen title beside them. What is on which shelf is decided in
//! [`okp_core::library_shelves`]; here it is only drawn.

use super::*;
use okp_core::library_shelves::{self, LibraryShelf};

/// A library with more rows than this is a plain grid that is read page by page.
pub(super) const SHELVED_ROWS: u64 = if cfg!(test) { 36 } else { 500 };
/// So many covers of a library are fetched before it is opened.
const COVERS_AHEAD: usize = 24;

/// What the pages remember while the Library is open.
#[derive(Default)]
pub(super) struct Pages {
    /// The shelves on screen with their widgets, and whether they are lists.
    drawn: RefCell<Vec<(LibraryShelf, bool, gtk::Box)>>,
    /// How far each page was scrolled when the viewer left it.
    places: RefCell<HashMap<String, f64>>,
    place_turn: Cell<u64>,
    width_turn: Cell<u64>,
    /// The title in the panel, and its card.
    pub(super) chosen: RefCell<Option<String>>,
    chosen_card: RefCell<glib::WeakRef<gtk::Button>>,
    pub(super) width: Cell<i32>,
    /// The library and the folder in it that opens once the library is listed.
    pending_inside: RefCell<Option<(String, String)>>,
    /// Back from the folder leads to the overview, where its card was pressed.
    from_overview: Cell<bool>,
    read_ahead: Cell<bool>,
    /// The title is put on the screen because it was pressed.
    pub(super) whole: Cell<bool>,
}

fn section_title(title: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(title));
    label.add_css_class("okp-library-shelf-title");
    label.set_xalign(0.0);
    label.set_ellipsize(pango::EllipsizeMode::End);
    label
}

/// A row of a shelf as the cards take it: a video goes into an entry, an album is one already.
pub(super) fn shelf_entry(row: &Value, private: bool) -> Value {
    if row["folder"] == true {
        return row.clone();
    }
    let mut item = row.clone();
    if private && let Some(fields) = item.as_object_mut() {
        for mark in ["position", "progress", "played", "lastPlayed"] {
            fields.remove(mark);
        }
    }
    let mut entry = json!({
        "id": item["id"].clone(),
        "title": item["title"].clone(),
        "year": item["year"].clone(),
        "folder": false,
        "artwork": item["artwork"].clone(),
    });
    // Among films an episode goes by its show, as on Home. Its own name and still say little
    // without the season around them.
    if let Some(label) = episode_label(&item)
        && let Some(series) = item["series"].as_str().filter(|name| !name.is_empty())
    {
        entry["title"] = series.into();
        entry["episodeLabel"] = label.into();
        entry["cover"] = item["seriesPoster"]["id"].clone();
    }
    if item["name"].is_string() {
        entry["title"] = item["name"].clone();
    }
    for key in ["why", "parts"] {
        if !item[key].is_null() {
            entry[key] = item[key].clone();
        }
    }
    entry["video"] = item;
    entry
}

fn entries_of(mut shelves: Vec<LibraryShelf>, private: bool) -> Vec<LibraryShelf> {
    for shelf in &mut shelves {
        for row in &mut shelf.rows {
            if !row["video"].is_object() {
                *row = shelf_entry(row, private);
            }
        }
    }
    shelves
}

impl Shelves {
    /// The overview: what to go on with, then what came to each library.
    pub(super) fn overview(&self, private: bool) -> Vec<LibraryShelf> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let shelves = library_shelves::overview(&self.continuing, &self.fresh, private, now);
        entries_of(shelves, private)
    }
}

impl Model {
    /// The shelves of the page on screen. None for a page that is one grid: a folder, a library of
    /// another kind, or a page that the viewer filters or sorts.
    fn shelves_on_screen(&self, private: bool) -> Option<Vec<LibraryShelf>> {
        if !self.filter.trim().is_empty() {
            return None;
        }
        let library = match &self.path[..] {
            [] => return Some(self.overview_shelves.clone()),
            [library] if self.sort == LibrarySort::Default => library,
            _ => return None,
        };
        if library.next.is_some() || !library.partial.is_empty() {
            return None;
        }
        let (continuing, next) = (&self.shelves.continuing, &self.shelves.next);
        let shelves = match self.kind_of(&library.root) {
            Some("movies") => library_shelves::films(&library.entries, continuing, private),
            Some("tvshows") => library_shelves::shows(&library.entries, continuing, next, private),
            Some("music") => library_shelves::albums(&library.entries),
            _ => return None,
        };
        // One shelf of everything says nothing that the grid does not.
        (shelves.len() > 1).then(|| entries_of(shelves, private))
    }

    fn kind_of(&self, root: &str) -> Option<&str> {
        let mut roots = self.roots.iter();
        roots.find(|known| known["id"] == *root)?["collection"].as_str()
    }

    /// Whether this library is laid out in shelves, which takes all of its rows.
    pub(super) fn is_shelved(&self, root: &str) -> bool {
        matches!(self.kind_of(root), Some("movies" | "tvshows" | "music"))
    }

    /// The open library will be laid out in shelves, and is still read.
    pub(super) fn waits_for_shelves(&self) -> bool {
        let [library] = &self.path[..] else {
            return false;
        };
        self.is_shelved(&library.root)
            && self.sort == LibrarySort::Default
            && self.filter.trim().is_empty()
            && library.loading
            && library.partial.is_empty()
            && library.next.is_some_and(|next| next < SHELVED_ROWS)
    }

    /// Keep the open library as it is, to show it at once when the viewer comes back.
    pub(super) fn keep_library(&mut self) {
        let Some(library) = self.path.first() else {
            return;
        };
        let whole = library.since.is_some_and(|since| since != UNKNOWN)
            && !(library.loading || library.stale || library.reload_folder)
            && library.partial.is_empty();
        if whole {
            let mut library = library.clone();
            library.filter.clear();
            self.kept.insert(library.root.clone(), library);
        }
    }
}

impl LibrarySurface {
    /// The keys work from every part of the page.
    pub(super) fn wire_pages(self: &Rc<Self>) {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let Some(me) = me.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let held = modifiers
                & (gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::ALT_MASK
                    | gdk::ModifierType::SHIFT_MASK);
            let browses = me.content.visible_child_name().as_deref() == Some("browse");
            let typing = me.toolbar.filter.has_focus()
                || me
                    .toolbar
                    .filter
                    .first_child()
                    .is_some_and(|field| field.has_focus());
            let done = match key {
                _ if !browses => false,
                gdk::Key::Page_Down if held == gdk::ModifierType::CONTROL_MASK => {
                    me.step_library(1)
                }
                gdk::Key::Page_Up if held == gdk::ModifierType::CONTROL_MASK => me.step_library(-1),
                gdk::Key::Left if held == gdk::ModifierType::ALT_MASK => me.step_back(),
                gdk::Key::Escape if held.is_empty() && !typing => me.step_back(),
                gdk::Key::Return | gdk::Key::KP_Enter if held.is_empty() && !typing => {
                    me.play_focused()
                }
                gdk::Key::Up | gdk::Key::Down | gdk::Key::Left | gdk::Key::Right
                    if held.is_empty() && !typing =>
                {
                    me.step_focus(key)
                }
                _ => false,
            };
            if done {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        self.page.add_controller(keys);
    }

    /// The keys of the page are those of its rows and lists, and not of the player behind it. Space
    /// stays with what plays, except in an open list.
    pub(crate) fn owns_key(
        &self,
        window: &impl IsA<gtk::Window>,
        key: gdk::Key,
        modifiers: gdk::ModifierType,
    ) -> bool {
        let held = modifiers
            & (gdk::ModifierType::CONTROL_MASK
                | gdk::ModifierType::ALT_MASK
                | gdk::ModifierType::SUPER_MASK);
        let focus = gtk::prelude::GtkWindowExt::focus(window);
        let Some(focus) = focus.filter(|focus| focus.is_mapped() && focus.is_ancestor(&self.page))
        else {
            return false;
        };
        let in_list = focus.ancestor(gtk::Popover::static_type()).is_some();
        match key {
            gdk::Key::Page_Up | gdk::Key::Page_Down => {
                held.is_empty() || held == gdk::ModifierType::CONTROL_MASK
            }
            gdk::Key::Left => held.is_empty() || held == gdk::ModifierType::ALT_MASK,
            gdk::Key::Up
            | gdk::Key::Down
            | gdk::Key::Right
            | gdk::Key::Home
            | gdk::Key::End
            | gdk::Key::Return
            | gdk::Key::KP_Enter
            | gdk::Key::Escape => held.is_empty(),
            gdk::Key::space => held.is_empty() && in_list,
            _ => false,
        }
    }

    fn focused(&self) -> Option<gtk::Widget> {
        let window = self.page.root().and_downcast::<gtk::Window>()?;
        let focus = gtk::prelude::GtkWindowExt::focus(&window)?;
        focus.is_ancestor(&self.page).then_some(focus)
    }

    /// Enter on a row plays it: the focus has put it on the screen already.
    fn play_focused(&self) -> bool {
        let Some(holder) = self.focused().and_then(|focus| {
            let holds = |widget: &gtk::Widget| widget.has_css_class("okp-library-holder");
            std::iter::successors(focus.parent(), gtk::Widget::parent).find(holds)
        }) else {
            return false;
        };
        let mut child = holder.first_child();
        while let Some(widget) = child {
            if widget.has_css_class("okp-library-resume")
                && let Some(button) = widget.downcast_ref::<gtk::Button>()
            {
                button.emit_clicked();
                return true;
            }
            child = widget.next_sibling();
        }
        false
    }

    /// The cards and rows on the page, from the top.
    fn cards(&self) -> Vec<gtk::Widget> {
        fn collect(widget: &gtk::Widget, found: &mut Vec<gtk::Widget>) {
            let is_card = [
                "okp-library-row",
                "okp-library-wide-card",
                "okp-library-edition",
            ]
            .iter()
            .any(|class| widget.has_css_class(class));
            if is_card {
                found.push(widget.clone());
                return;
            }
            let mut child = widget.first_child();
            while let Some(widget) = child {
                collect(&widget, found);
                child = widget.next_sibling();
            }
        }
        let mut found = Vec::new();
        for list in [
            self.shelves_box.upcast_ref(),
            self.grid.upcast_ref::<gtk::Widget>(),
        ] {
            if list.is_visible() {
                collect(list, &mut found);
            }
        }
        found
    }

    /// The arrows go to the nearest card in their direction, and from the first column to the
    /// libraries and back. In the words of a title GTK moves the focus.
    fn step_focus(&self, key: gdk::Key) -> bool {
        let Some(focus) = self.focused() else {
            return false;
        };
        if focus.ancestor(gtk::Popover::static_type()).is_some() {
            return false;
        }
        let cards = self.cards();
        let chosen = || {
            let card = self.pages.chosen_card.borrow().upgrade();
            card.map(|card| card.upcast::<gtk::Widget>())
                .filter(|card| card.is_mapped())
                .or_else(|| cards.first().cloned())
        };
        if focus.has_css_class("okp-library-side-row") {
            return match key {
                gdk::Key::Right => chosen().is_some_and(|card| card.grab_focus()),
                gdk::Key::Left => true,
                _ => false,
            };
        }
        let Some(from) = cards
            .iter()
            .find(|card| focus == **card || focus.is_ancestor(*card))
        else {
            return false;
        };
        let Some(here) = from.compute_bounds(&self.page) else {
            return false;
        };
        let (across, forth) = match key {
            gdk::Key::Left => (true, -1.0),
            gdk::Key::Right => (true, 1.0),
            gdk::Key::Up => (false, -1.0),
            _ => (false, 1.0),
        };
        let centre = |area: &gtk::graphene::Rect| {
            (
                area.x() + area.width() / 2.0,
                area.y() + area.height() / 2.0,
            )
        };
        let (x, y) = centre(&here);
        let nearest = cards
            .iter()
            .filter(|card| *card != from)
            .filter_map(|card| {
                let (cx, cy) = centre(&card.compute_bounds(&self.page)?);
                let (along, aside) = if across {
                    ((cx - x) * forth, (cy - y).abs())
                } else {
                    ((cy - y) * forth, (cx - x).abs())
                };
                // Side by side means on the same line.
                let fits = along > 4.0 && (!across || aside < here.height() / 2.0);
                fits.then_some((along + aside * 3.0, card))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0));
        match nearest {
            Some((_, card)) => {
                card.grab_focus();
                self.reveal(card);
                true
            }
            None if key == gdk::Key::Left => {
                let active = self.active_library();
                let buttons = self.toolbar.collection_buttons();
                let button = buttons.iter().find(|(id, _)| *id == active);
                button.is_some_and(|(_, button)| button.grab_focus())
            }
            None => across || key == gdk::Key::Down,
        }
    }

    /// Open the library after or before the one on screen.
    fn step_library(&self, step: isize) -> bool {
        let buttons = self.toolbar.collection_buttons();
        let active = self.active_library();
        let Some(at) = buttons.iter().position(|(id, _)| *id == active) else {
            return false;
        };
        let Some((id, _)) = at
            .checked_add_signed(step)
            .and_then(|next| buttons.get(next))
        else {
            return true; // the first and the last one stay
        };
        self.open_root(id);
        let buttons = self.toolbar.collection_buttons();
        if let Some((_, button)) = buttons.iter().find(|(known, _)| known == id) {
            button.grab_focus();
        }
        true
    }

    fn step_back(&self) -> bool {
        let inside = self.model.borrow().path.len() > 1;
        if inside {
            self.back();
        }
        inside
    }

    pub(super) fn active_library(&self) -> String {
        if self.showing_computer.get() {
            return COMPUTER_ID.to_owned();
        }
        let model = self.model.borrow();
        let library = model.path.first().map(|folder| folder.root.clone());
        library.unwrap_or_default()
    }

    // The title on the screen.

    /// The width of the window. The page cannot tell it: what it shows may need more than there is.
    pub(crate) fn set_width(&self, width: i32) {
        if self.pages.width.get() == width {
            return;
        }
        let stood = self.stand();
        self.pages.width.set(width);
        let turn = self.pages.width_turn.get() + 1;
        self.pages.width_turn.set(turn);
        let me = self.me.borrow().clone();
        // A window that is being dragged has many widths.
        glib::timeout_add_local_once(Duration::from_millis(60), move || {
            if let Some(me) = me.upgrade()
                && me.pages.width_turn.get() == turn
            {
                me.width_changed(stood);
            }
        });
    }

    fn width_changed(&self, stood: cinema::Stand) {
        self.lay_out_stage();
        if self.stand() == stood {
            self.refresh_screen();
        } else {
            self.stand_changed();
        }
        // The cards of the overview have the width of their columns.
        self.clear_shelves();
        if self.model.borrow().user.is_some() {
            self.render_changes();
        }
    }

    /// The viewer pressed a title: also its people and chapters are shown, and it is in sight.
    pub(super) fn show_whole(&self, entry: &Value, card: Option<&gtk::Button>) {
        self.pages.whole.set(true);
        self.choose(entry, card, Duration::ZERO);
        self.pages.whole.set(false);
        if self.stand() == cinema::Stand::Page {
            self.scroller.vadjustment().set_value(0.0);
        } else if let Some(card) = card {
            self.reveal(card.upcast_ref());
        }
    }

    fn reveal(&self, card: &gtk::Widget) {
        let Some(list) = self.scroller.child() else {
            return;
        };
        let Some(bounds) = card.compute_bounds(&list) else {
            return;
        };
        let adjustment = self.scroller.vadjustment();
        // Of the widget inside the viewport, whose top scrolls away.
        let top = f64::from(bounds.y());
        let (shown, page) = (adjustment.value(), adjustment.page_size());
        let inner = if list.is::<gtk::Viewport>() {
            top + shown
        } else {
            top
        };
        let bottom = inner + f64::from(bounds.height());
        if inner < shown {
            adjustment.set_value(inner - 12.0);
        } else if bottom > shown + page {
            adjustment.set_value((bottom - page + 12.0).min(inner - 12.0));
        }
    }

    /// The card of the title on the screen.
    pub(super) fn choose_card(&self, card: &gtk::Button) {
        if let Some(before) = self.pages.chosen_card.borrow().upgrade() {
            before.remove_css_class("is-chosen");
        }
        card.add_css_class("is-chosen");
        self.pages.chosen_card.replace(card.downgrade());
    }

    /// A card that is drawn anew for the title on the screen.
    pub(super) fn mark_chosen(&self, card: &gtk::Button, id: &str) {
        if self.pages.chosen.borrow().as_deref() == Some(id) {
            self.choose_card(card);
        }
    }

    // Where the viewer was.

    pub(super) fn remember_place(&self) {
        if self.showing_computer.get() {
            return;
        }
        let place = self.scroller.vadjustment().value();
        let key = self.view_key();
        self.pages.places.borrow_mut().insert(key, place);
    }

    /// The page on screen starts at its top, or where the viewer left it.
    pub(super) fn go_to_place(&self, known: bool) {
        let turn = self.pages.place_turn.get() + 1;
        self.pages.place_turn.set(turn);
        let place = self.pages.places.borrow().get(&self.view_key()).copied();
        let place = place.filter(|_| known).unwrap_or(0.0);
        let adjustment = self.scroller.vadjustment();
        adjustment.set_value(place);
        if place <= 0.0 {
            return;
        }
        // The cards have no height before they are laid out.
        let (me, frames) = (self.me.borrow().clone(), Cell::new(0));
        self.scroller.add_tick_callback(move |_, _| {
            let current = me.upgrade().map(|me| me.pages.place_turn.get());
            if current != Some(turn) {
                return glib::ControlFlow::Break;
            }
            adjustment.set_value(place);
            frames.set(frames.get() + 1);
            if (adjustment.value() - place).abs() < 1.0 && frames.get() > 2 || frames.get() > 40 {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    // Folders that open from somewhere else.

    /// Open a show or an album from the overview or the panel: its library first, then the folder.
    pub(super) fn open_inside(&self, library: &str, folder: &str) {
        let from_overview = self.model.borrow().path.is_empty() && !self.showing_computer.get();
        let inside = {
            let model = self.model.borrow();
            matches!(&model.path[..], [open] if open.root == library)
        };
        if !inside {
            self.open_root(library);
        }
        let wanted = (library.to_owned(), folder.to_owned());
        self.pages.pending_inside.replace(Some(wanted));
        self.pages.from_overview.set(from_overview);
        self.open_pending_inside();
    }

    /// The viewer chose another page.
    pub(super) fn forget_pending_inside(&self) {
        self.pages.pending_inside.take();
        self.pages.from_overview.set(false);
    }

    /// The library is listed now, or a part of it. True when the folder opened.
    pub(super) fn open_pending_inside(&self) -> bool {
        let Some((library, folder)) = self.pages.pending_inside.borrow().clone() else {
            return false;
        };
        let (entry, more) = {
            let model = self.model.borrow();
            let [open] = &model.path[..] else {
                return false;
            };
            if open.root != library {
                return false;
            }
            let mut rows = open.entries.iter();
            let entry = rows.find(|row| row["id"] == folder && row["folder"] == true);
            (entry.cloned(), open.next.is_some())
        };
        if let Some(entry) = entry {
            self.pages.pending_inside.take();
            let from_overview = self.pages.from_overview.get();
            self.open_folder(&entry);
            self.pages.from_overview.set(from_overview);
            return true;
        }
        if more {
            self.load_more();
        } else {
            self.pages.pending_inside.take();
        }
        false
    }

    /// Whether Back leads to the overview now.
    pub(super) fn returns_to_overview(&self) -> bool {
        self.model.borrow().path.len() == 2 && self.pages.from_overview.take()
    }

    // Libraries that are read before they are opened.

    /// Read the films and the shows while the viewer looks at the overview, so that they open at
    /// once. Once per policy: what changes later comes as news.
    pub(super) fn read_libraries_ahead(&self) {
        if self.pages.read_ahead.replace(true) {
            return;
        }
        let roots: Vec<Value> = {
            let model = self.model.borrow();
            let id = |root: &Value| root["id"].as_str().unwrap_or_default().to_owned();
            let wanted = |root: &&Value| {
                let id = id(root);
                model.is_shelved(&id) && !is_music_collection(root) && !model.kept.contains_key(&id)
            };
            model.roots.iter().filter(wanted).cloned().collect()
        };
        for root in roots {
            if let Some(folder) = library_folder(&root) {
                self.read_ahead_from(folder, 0);
            }
        }
    }

    pub(super) fn forget_read_ahead(&self) {
        self.pages.read_ahead.set(false);
    }

    fn read_ahead_from(&self, mut folder: Folder, offset: u64) {
        let hidings = self.hidings.get();
        let policy = self.policy_turn.get();
        let root = folder.root.clone();
        let me = self.me.borrow().clone();
        // The client has one place in a library. Who opens it reads it from there.
        let wanted = {
            let root = root.clone();
            move || {
                me.upgrade().is_some_and(|me| {
                    let model = me.model.borrow();
                    me.policy_turn.get() == policy
                        && model.path.first().is_none_or(|open| open.root != root)
                        && !model.kept.contains_key(&root)
                })
            }
        };
        let request = json!({"action":"children","root":root,"parent":root,"offset":offset,
            "ahead":true});
        self.send_while(request, wanted.clone(), move |me, reply| {
            if !wanted() || me.hidings.get() != hidings || me.policy_owed.get() {
                return;
            }
            let complete = reply["error"].is_null()
                && reply["accessDenied"] != true
                && reply["missing"].is_null();
            let Some(rows) = reply["entries"].as_array().filter(|_| complete) else {
                return; // it is read, and says why, when it is opened
            };
            folder.entries.extend(rows.iter().cloned());
            folder.since = reply["news"].as_u64();
            folder.filter_locally = reply["filterLocally"] == true;
            folder.next = reply["nextOffset"].as_u64().filter(|next| *next > offset);
            if let Some(next) = folder.next.filter(|next| *next < SHELVED_ROWS) {
                me.read_ahead_from(folder, next);
                return;
            }
            if folder.since.is_none() {
                return;
            }
            let covers: Vec<String> = {
                let model = me.model.borrow();
                let continuing = &model.shelves.continuing;
                let shelves = match model.kind_of(&folder.root) {
                    Some("movies") => library_shelves::films(&folder.entries, continuing, false),
                    _ => Vec::new(),
                };
                let first = shelves.iter().flat_map(|shelf| &shelf.rows);
                let rows = first.chain(&folder.entries);
                rows.filter_map(|row| entry_cover(row).map(str::to_owned))
                    .take(COVERS_AHEAD)
                    .collect()
            };
            let root = folder.root.clone();
            me.model.borrow_mut().kept.insert(root, folder);
            me.fetch_artwork(covers);
        });
    }

    // Drawing.

    /// Draw the page on screen as shelves, if it has any. What did not change stays as it is.
    pub(super) fn render_shelves(&self, list: bool) -> bool {
        let private = self.state.borrow().private_session;
        let shelves = self.model.borrow().shelves_on_screen(private);
        let Some(mut shelves) = shelves.filter(|_| !self.showing_computer.get()) else {
            self.clear_shelves();
            self.grid.set_visible(true);
            return false;
        };
        // What to go on with is on the screen, and not among the cards.
        shelves.retain(|shelf| !shelf.leads);
        let overview = self.model.borrow().path.is_empty();
        let columns = self.overview_columns(shelves.len());
        let side_by_side = overview && columns > 1;
        self.shelves_box.set_orientation(if side_by_side {
            gtk::Orientation::Horizontal
        } else {
            gtk::Orientation::Vertical
        });
        self.shelves_box.set_homogeneous(side_by_side);
        self.shelves_box
            .set_spacing(if side_by_side { 24 } else { 0 });
        let card = overview.then(|| self.wide_card_width(columns));
        let before = self.pages.drawn.take();
        if before.is_empty() {
            self.clear_grid();
            self.forget_waiting_stills();
        }
        self.grid.set_visible(false);
        self.shelves_box.set_visible(true);
        let (mut stays, mut gone): (Vec<_>, Vec<_>) = (Vec::new(), Vec::new());
        for drawn in before {
            // A shelf of the overview is drawn anew when it changes. In a library only what came or
            // went is, so the place and the focus stay.
            let same = |shelf: &LibraryShelf| {
                drawn.0 == *shelf || !overview && drawn.0.title == shelf.title
            };
            if drawn.1 == list && shelves.iter().any(same) {
                stays.push(drawn);
            } else {
                gone.push(drawn);
            }
        }
        for (_, _, widget) in gone {
            self.shelves_box.remove(&widget);
        }
        let mut drawn = Vec::new();
        let mut above: Option<gtk::Box> = None;
        for shelf in shelves {
            let same =
                |known: &LibraryShelf| *known == shelf || !overview && known.title == shelf.title;
            let known = stays.iter().position(|(known, _, _)| same(known));
            let widget = match known {
                Some(at) => {
                    let (before, _, widget) = stays.swap_remove(at);
                    if before != shelf {
                        self.patch_shelf(&widget, &before, &shelf, list);
                    }
                    self.shelves_box
                        .reorder_child_after(&widget, above.as_ref());
                    widget
                }
                None => {
                    let widget = self.shelf_widget(&shelf, list, card);
                    self.shelves_box.insert_child_after(&widget, above.as_ref());
                    widget
                }
            };
            above = Some(widget.clone());
            drawn.push((shelf, list, widget));
        }
        self.pages.drawn.replace(drawn);
        true
    }

    /// Change only the cards whose rows came, went or are others now.
    fn patch_shelf(
        &self,
        widget: &gtk::Box,
        before: &LibraryShelf,
        shelf: &LibraryShelf,
        list: bool,
    ) {
        let Some(grid) = widget.last_child().and_downcast::<gtk::FlowBox>() else {
            return;
        };
        if let Some(head) = widget.first_child() {
            widget.remove(&head);
        }
        widget.prepend(&self.shelf_head(shelf));
        let mut index = 0;
        let mut stays = Vec::new();
        for row in &before.rows {
            if shelf.rows.contains(row) {
                stays.push(row);
                index += 1;
            } else if let Some(card) = grid.child_at_index(index) {
                grid.remove(&card);
            }
        }
        // What stays in another order is put anew from there on.
        let mut wanted = shelf.rows.iter().filter(|row| stays.contains(row));
        let kept = stays.iter().zip(wanted.by_ref());
        let kept = kept.take_while(|(old, new)| *old == new).count();
        while let Some(card) = grid.child_at_index(kept as i32) {
            grid.remove(&card);
        }
        stays.truncate(kept);
        let mut drawn = stays.into_iter().peekable();
        let mut fresh = Vec::new();
        for (index, row) in shelf.rows.iter().enumerate() {
            if drawn.next_if(|known| *known == row).is_some() {
                continue;
            }
            grid.insert(&self.shelf_card(row, list), index as i32);
            fresh.push(row);
        }
        self.fetch_covers(&fresh);
    }

    fn shelf_card(&self, row: &Value, list: bool) -> gtk::Widget {
        if list {
            self.cinema_row(row)
        } else {
            self.sleeve(row)
        }
    }

    fn fetch_covers(&self, rows: &[&Value]) {
        let covers = rows.iter().filter_map(|row| entry_cover(row));
        self.fetch_artwork(covers.map(str::to_owned).collect());
        let bare = rows.iter().filter_map(|row| entry_without_picture(row));
        self.make_stills(bare.map(str::to_owned).collect());
    }

    /// The name of a shelf, and when its longest title ends.
    fn shelf_head(&self, shelf: &LibraryShelf) -> gtk::Box {
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        head.add_css_class("okp-library-shelf-head");
        let title = section_title(shelf.title);
        title.set_hexpand(true);
        head.append(&title);
        if let Some(ends) = self.ends_by(shelf.title, &shelf.rows) {
            let ends = gtk::Label::new(Some(&ends));
            ends.add_css_class("okp-library-row-meta");
            head.append(&ends);
        }
        head
    }

    /// The rows of all shelves on the page, the title to go on with first.
    pub(super) fn shelf_rows(&self) -> Vec<Value> {
        let model = self.model.borrow();
        let lead = model.overview_shelves.iter();
        let lead = lead.filter(|shelf| shelf.leads && model.path.is_empty());
        let mut rows: Vec<Value> = lead.flat_map(|shelf| shelf.rows.clone()).collect();
        let drawn = self.pages.drawn.borrow();
        rows.extend(drawn.iter().flat_map(|(shelf, _, _)| shelf.rows.clone()));
        rows
    }

    pub(super) fn clear_shelves(&self) {
        for (_, _, widget) in self.pages.drawn.take() {
            self.shelves_box.remove(&widget);
        }
        self.shelves_box.set_visible(false);
    }

    /// `card`: the width of a card of the overview, whose shelves are columns of them.
    fn shelf_widget(&self, shelf: &LibraryShelf, list: bool, card: Option<i32>) -> gtk::Box {
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.add_css_class("okp-library-shelf");
        let title = section_title(shelf.title);
        if let Some(library) = shelf.library.clone() {
            let button = gtk::Button::new();
            button.add_css_class("okp-library-shelf-link");
            button.set_has_frame(false);
            button.set_halign(gtk::Align::Start);
            button.set_child(Some(&title));
            button.set_tooltip_text(Some("Open this library"));
            let me = self.me.borrow().clone();
            button.connect_clicked(move |_| {
                if let Some(me) = me.upgrade() {
                    me.open_root(&library);
                }
            });
            column.append(&button);
        } else {
            column.append(&self.shelf_head(shelf));
        }
        if let Some(width) = card {
            for row in &shelf.rows {
                column.append(&self.wide_card(row, width));
            }
            return column; // these cards ask for their own pictures
        }
        let grid = gtk::FlowBox::new();
        grid.add_css_class("okp-library-grid");
        grid.set_selection_mode(gtk::SelectionMode::None);
        grid.set_homogeneous(false);
        grid.set_hexpand(true);
        grid.set_valign(gtk::Align::Start);
        grid.set_min_children_per_line(1);
        grid.set_max_children_per_line(if list { 1 } else { 12 });
        grid.set_column_spacing(GRID_COLUMN_SPACING);
        grid.set_row_spacing(if list { 0 } else { 8 });
        if list {
            grid.add_css_class("is-list");
        }
        for row in &shelf.rows {
            grid.insert(&self.shelf_card(row, list), -1);
        }
        column.append(&grid);
        self.fetch_covers(&shelf.rows.iter().collect::<Vec<_>>());
        column
    }

    /// What the panel offers beyond the title itself: all episodes of its show, or the other takes of
    /// a recording.
    pub(super) fn panel_relatives(&self, entry: &Value) -> Option<gtk::Widget> {
        let column = gtk::Box::new(gtk::Orientation::Vertical, 4);
        if let Some(show) = library_shelves::show_of(entry) {
            let library = {
                let model = self.model.borrow();
                let listed = entry["video"]["library"].as_str().map(str::to_owned);
                let open = model.path.first().map(|open| open.root.clone());
                let first = model
                    .roots
                    .iter()
                    .find(|root| root["collection"] == "tvshows")
                    .and_then(|root| root["id"].as_str().map(str::to_owned));
                let shows = |id: &String| model.kind_of(id) == Some("tvshows");
                listed.or(open.filter(shows)).or(first)?
            };
            let button = gtk::Button::with_label("All episodes");
            button.add_css_class("okp-library-secondary-btn");
            button.set_has_frame(false);
            button.set_halign(gtk::Align::Start);
            let (me, show) = (self.me.borrow().clone(), show.to_owned());
            button.connect_clicked(move |_| {
                if let Some(me) = me.upgrade() {
                    me.open_inside(&library, &show);
                }
            });
            column.append(&button);
        }
        let parts = entry["parts"].as_array().into_iter().flatten();
        for part in parts {
            let (Some(id), Some(title)) = (part["id"].as_str(), part["title"].as_str()) else {
                continue;
            };
            let button = gtk::Button::with_label(title);
            button.add_css_class("okp-library-secondary-btn");
            button.set_has_frame(false);
            button.set_halign(gtk::Align::Start);
            let (me, id) = (self.me.borrow().clone(), id.to_owned());
            button.connect_clicked(move |_| {
                if let Some(me) = me.upgrade() {
                    me.open_from_folder(id.clone(), VideoStart::Beginning);
                }
            });
            column.append(&button);
        }
        column.first_child()?;
        Some(column.upcast())
    }
}

/// Where a title was left, in seconds.
pub(super) fn entry_place(entry: &Value) -> f64 {
    entry["video"]["position"]
        .as_f64()
        .or_else(|| entry["position"].as_f64())
        .filter(|place| place.is_finite() && *place > 0.0)
        .unwrap_or(0.0)
}

/// A library that nothing was read of yet.
pub(super) fn library_folder(root: &Value) -> Option<Folder> {
    let id = root["id"].as_str()?;
    Some(Folder {
        root: id.to_owned(),
        id: id.to_owned(),
        title: root["title"].as_str().unwrap_or("Library").to_owned(),
        music: is_music_collection(root),
        entries: Vec::new(),
        next: Some(0),
        filter_locally: false,
        partial: Default::default(),
        reload_folder: false,
        loading: false,
        filter: String::new(),
        since: None,
        opened: NEXT_OPENING.fetch_add(1, Ordering::Relaxed),
        stale: false,
    })
}
