//! The browse top bar: one quiet row above the content, and nothing else around it.
//!
//! Left, the destinations as plain text tabs. In the centre, only while something is parked,
//! a chip that names it and returns to it. Right, one command field that searches and opens
//! links, and one menu for everything that is not a destination. There is no sidebar, no
//! footer, no button that is really a state, and no window button the desktop already draws.

use super::*;
use okp_core::recents_shelf::HistoryItem;

/// The destinations, in the order the tabs show them.
pub(crate) const TABS: [(IdlePage, &str); 5] = [
    (IdlePage::Welcome, "Home"),
    (IdlePage::Youtube, "YouTube"),
    (IdlePage::Library, "Library"),
    (IdlePage::Music, "Music"),
    (IdlePage::History, "History"),
];

/// The tab a page belongs to: Now Playing is part of Music.
pub(crate) fn tab_of(page: IdlePage) -> IdlePage {
    match page {
        IdlePage::NowPlaying => IdlePage::Music,
        page => page,
    }
}

#[derive(Clone, Copy)]
enum BarGlyph {
    /// An eye with a stroke through it: the private session.
    EyeSlash,
    /// Three dots in a row: the menu.
    More,
    /// A speech bubble with an exclamation mark: Send Feedback.
    Feedback,
}

/// A small line glyph in the bar's own colour, for the two icons the shipped set lacks.
fn bar_glyph(kind: BarGlyph, size: i32) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(size);
    area.set_content_height(size);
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
        cr.set_line_width(1.4);
        match kind {
            BarGlyph::EyeSlash => {
                cr.move_to(2.0, 8.0);
                cr.curve_to(4.1, 4.6, 11.9, 4.6, 14.0, 8.0);
                cr.curve_to(11.9, 11.4, 4.1, 11.4, 2.0, 8.0);
                cr.close_path();
                let _ = cr.stroke();
                cr.arc(8.0, 8.0, 1.7, 0.0, std::f64::consts::TAU);
                let _ = cr.stroke();
                cr.move_to(3.2, 13.0);
                cr.line_to(12.8, 3.0);
                let _ = cr.stroke();
            }
            BarGlyph::More => {
                for x in [3.4, 8.0, 12.6] {
                    cr.arc(x, 8.0, 1.25, 0.0, std::f64::consts::TAU);
                    let _ = cr.fill();
                }
            }
            BarGlyph::Feedback => {
                // Rounded speech bubble + exclamation mark.
                cr.move_to(3.0, 3.0);
                cr.line_to(13.0, 3.0);
                cr.curve_to(14.0, 3.0, 14.2, 3.4, 14.2, 4.4);
                cr.line_to(14.2, 10.2);
                cr.curve_to(14.2, 11.2, 13.8, 11.6, 12.8, 11.6);
                cr.line_to(6.8, 11.6);
                cr.line_to(3.6, 14.2);
                cr.line_to(4.2, 11.6);
                cr.line_to(3.2, 11.6);
                cr.curve_to(2.2, 11.6, 1.8, 11.2, 1.8, 10.2);
                cr.line_to(1.8, 4.4);
                cr.curve_to(1.8, 3.4, 2.2, 3.0, 3.0, 3.0);
                let _ = cr.stroke();
                cr.move_to(8.0, 5.2);
                cr.line_to(8.0, 7.6);
                let _ = cr.stroke();
                cr.arc(8.0, 9.6, 0.75, 0.0, std::f64::consts::TAU);
                let _ = cr.fill();
            }
        }
        let _ = cr.restore();
    });
    area
}

/// Side of the chip's artwork and of a command result's leading cell.
const CHIP_ART: i32 = 24;
/// Every command result starts with a square of this size, so every title starts at one x.
const COMMAND_LEADING: i32 = 32;

/// What the now-playing chip shows.
pub(crate) struct ChipModel<'a> {
    pub(crate) title: &'a str,
    pub(crate) position: f64,
    pub(crate) duration: f64,
    pub(crate) paused: bool,
    pub(crate) audio: bool,
    /// A poster file on disk, for a film.
    pub(crate) poster: Option<&'a str>,
    /// When that file was written: it can be replaced under the same name.
    pub(crate) poster_modified: Option<std::time::SystemTime>,
    /// Album artwork already in memory, with a key that changes when the artwork does.
    pub(crate) texture: Option<(&'a gdk::Texture, &'a str)>,
    /// The album's name and artist, for the sleeve Music draws where the files carry no
    /// picture: the chip shows which album is playing, never a generic note.
    pub(crate) sleeve: Option<(&'a str, Option<&'a str>)>,
    pub(crate) tooltip: &'a str,
}

/// The time the chip shows: what is left, or the position where the length is unknown.
pub(crate) fn chip_time(position: f64, duration: f64) -> String {
    if duration > 0.0 {
        format!(
            "\u{2212}{}",
            okp_core::music_library::format_clock((duration - position).max(0.0))
        )
    } else {
        okp_core::music_library::format_clock(position)
    }
}

/// The parked media, in the centre of the bar: artwork, title, time left, Play/Pause.
/// Clicking it returns to the media; its context menu holds Up Next.
pub(crate) struct NowChip {
    pub(crate) root: gtk::Box,
    pub(crate) body: gtk::Button,
    pub(crate) play: gtk::Button,
    pub(crate) up_next: gtk::Button,
    art_frame: gtk::Overlay,
    art_glyph: gtk::Image,
    art: gtk::Picture,
    art_sleeve: RefCell<Option<gtk::Widget>>,
    art_key: RefCell<Option<String>>,
    title: gtk::Label,
    time: gtk::Label,
    menu: gtk::Popover,
    shown: Cell<bool>,
}

impl NowChip {
    fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.add_css_class("okp-now-chip");
        root.set_valign(gtk::Align::Center);
        root.set_visible(false);

        let body = gtk::Button::new();
        body.add_css_class("okp-now-chip-body");
        body.set_has_frame(false);
        let body_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let art_frame = gtk::Overlay::new();
        art_frame.add_css_class("okp-now-chip-art");
        art_frame.set_overflow(gtk::Overflow::Hidden);
        art_frame.set_size_request(CHIP_ART, CHIP_ART);
        art_frame.set_valign(gtk::Align::Center);
        let art_glyph = gtk::Image::from_icon_name("okp-video-x-generic-symbolic");
        art_glyph.set_pixel_size(13);
        art_glyph.set_halign(gtk::Align::Center);
        art_glyph.set_valign(gtk::Align::Center);
        art_frame.set_child(Some(&art_glyph));
        let art = gtk::Picture::new();
        art.set_content_fit(gtk::ContentFit::Cover);
        art.set_can_shrink(true);
        art.set_visible(false);
        art_frame.add_overlay(&art);
        art_frame.set_measure_overlay(&art, false);
        body_box.append(&art_frame);
        let title = gtk::Label::new(None);
        title.add_css_class("okp-now-chip-title");
        title.set_xalign(0.0);
        title.set_width_chars(4);
        title.set_max_width_chars(22);
        title.set_ellipsize(pango::EllipsizeMode::End);
        body_box.append(&title);
        let time = gtk::Label::new(None);
        time.add_css_class("okp-now-chip-time");
        body_box.append(&time);
        body.set_child(Some(&body_box));
        root.append(&body);

        let play = gtk::Button::from_icon_name("okp-media-playback-pause-symbolic");
        play.add_css_class("okp-now-chip-play");
        play.set_has_frame(false);
        play.set_valign(gtk::Align::Center);
        play.set_tooltip_text(Some("Pause"));
        root.append(&play);

        // The context menu: what plays after this.
        let menu = gtk::Popover::new();
        menu.add_css_class("okp-browse-popover");
        menu.set_has_arrow(false);
        menu.set_position(gtk::PositionType::Bottom);
        let menu_list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        menu_list.add_css_class("okp-history-actions-popover");
        let up_next = history_action_button("okp-view-list-symbolic", "Up Next");
        {
            let menu = menu.clone();
            up_next.connect_clicked(move |_| menu.popdown());
        }
        menu_list.append(&up_next);
        menu.set_child(Some(&menu_list));
        menu.set_parent(&root);
        {
            let menu = menu.clone();
            root.connect_destroy(move |_| menu.unparent());
        }
        let secondary = gtk::GestureClick::new();
        secondary.set_button(gdk::BUTTON_SECONDARY);
        {
            let menu = menu.clone();
            secondary.connect_pressed(move |gesture, _, _, _| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                menu.popup();
            });
        }
        root.add_controller(secondary);

        Self {
            root,
            body,
            play,
            up_next,
            art_frame,
            art_glyph,
            art,
            art_sleeve: RefCell::new(None),
            art_key: RefCell::new(None),
            title,
            time,
            menu,
            shown: Cell::new(false),
        }
    }

    /// What a narrow bar keeps of the chip. The cover and Play/Pause always stay.
    pub(crate) fn set_room(&self, room: okp_core::shell_layout::TopBarRoom) {
        self.title.set_visible(room.chip_title);
        if self.title.max_width_chars() != room.chip_title_chars {
            self.title.set_max_width_chars(room.chip_title_chars);
        }
        self.time.set_visible(room.chip_time);
    }

    pub(crate) fn is_shown(&self) -> bool {
        self.shown.get()
    }

    /// Show the chip for parked media, or hide it when nothing is parked.
    pub(crate) fn update(&self, model: Option<ChipModel<'_>>) {
        let Some(model) = model else {
            if self.shown.replace(false) {
                self.menu.popdown();
                self.root.set_visible(false);
            }
            return;
        };
        if !self.shown.replace(true) {
            self.root.set_visible(true);
        }
        let title = okp_core::shell_layout::presentation_title(model.title);
        if self.title.text() != title {
            self.title.set_text(title);
        }
        if self.body.tooltip_text().as_deref() != Some(model.tooltip) {
            self.body.set_tooltip_text(Some(model.tooltip));
        }
        let time = chip_time(model.position, model.duration);
        if self.time.text() != time {
            self.time.set_text(&time);
        }
        let (icon, tooltip) = if model.paused {
            ("okp-media-playback-start-symbolic", "Play")
        } else {
            ("okp-media-playback-pause-symbolic", "Pause")
        };
        if self.play.icon_name().as_deref() != Some(icon) {
            self.play.set_icon_name(icon);
            self.play.set_tooltip_text(Some(tooltip));
        }
        let key = match (model.texture, model.poster, model.sleeve) {
            (Some((_, key)), _, _) => format!("texture:{key}"),
            (None, Some(path), _) => format!("file:{path}:{:?}", model.poster_modified),
            (None, None, Some((album, artist))) => {
                format!("sleeve:{album}:{}", artist.unwrap_or_default())
            }
            (None, None, None) => format!("glyph:{}", model.audio),
        };
        if self.art_key.borrow().as_deref() != Some(key.as_str()) {
            *self.art_key.borrow_mut() = Some(key);
            self.art_glyph.set_icon_name(Some(if model.audio {
                "okp-audio-x-generic-symbolic"
            } else {
                "okp-video-x-generic-symbolic"
            }));
            match (model.texture, model.poster.map(Path::new)) {
                (Some((texture, _)), _) => {
                    self.art.set_paintable(Some(texture));
                    self.art.set_visible(true);
                }
                (None, Some(path)) if path.is_file() => {
                    self.art.set_filename(Some(path));
                    self.art.set_visible(true);
                }
                _ => {
                    self.art.set_paintable(gdk::Paintable::NONE);
                    self.art.set_visible(false);
                }
            }
            if let Some(previous) = self.art_sleeve.borrow_mut().take() {
                self.art_frame.remove_overlay(&previous);
            }
            if !self.art.is_visible()
                && let Some((album, artist)) = model.sleeve
            {
                let sleeve = crate::music_view::rounded_artwork(
                    None,
                    album,
                    artist,
                    CHIP_ART,
                    "okp-now-chip-sleeve",
                );
                sleeve.set_can_target(false);
                self.art_frame.add_overlay(&sleeve);
                self.art_frame.set_measure_overlay(&sleeve, false);
                *self.art_sleeve.borrow_mut() = Some(sleeve.upcast());
            }
            if self.art.is_visible() || self.art_sleeve.borrow().is_some() {
                self.art_frame.add_css_class("has-art");
            } else {
                self.art_frame.remove_css_class("has-art");
            }
        }
    }
}

/// What activating a command result does.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CommandAction {
    Youtube,
    OpenLink(String),
    History(PlaylistItem),
    Album(String),
    Movie { id: String, position: f64 },
    OpenFile,
}

/// What a result shows in front of its text. Each is drawn in the same square cell.
#[derive(PartialEq)]
pub(crate) enum CommandLeading {
    Icon(&'static str),
    /// A history item's picture or glyph; `false` marks media that is gone.
    Thumb(Box<HistoryItem>, bool),
    /// An album: its cover, or its sleeve where the files carry none.
    Cover {
        texture: Option<gdk::Texture>,
        album: String,
        artist: Option<String>,
    },
}

/// One result of the command field.
#[derive(PartialEq)]
pub(crate) struct CommandRow {
    pub(crate) leading: CommandLeading,
    pub(crate) title: String,
    pub(crate) detail: String,
    /// Where the result comes from ("History", "Music", "Library"): results of one group
    /// are listed under one quiet heading. Empty for the commands.
    pub(crate) group: &'static str,
    /// The key that runs the result, when it has one.
    pub(crate) hint: String,
    pub(crate) action: CommandAction,
}

type CommandProvider = Rc<dyn Fn(&str) -> Vec<CommandRow>>;
type CommandActivator = Rc<dyn Fn(CommandAction)>;
type CommandActiveHandler = Rc<dyn Fn(bool)>;

/// "Search or paste a link": one field for finding something already known to the player,
/// opening a pasted link, and opening a file.
pub(crate) struct CommandField {
    /// The field and the key hint drawn inside it.
    pub(crate) slot: gtk::Overlay,
    pub(crate) entry: gtk::Entry,
    hint: gtk::Label,
    /// The field's stand-in where only an icon fits.
    pub(crate) icon_button: gtk::Button,
    /// The results, shown under the bar while the field is in use.
    pub(crate) results: gtk::Box,
    rows: RefCell<Vec<gtk::Button>>,
    /// What the buttons show.
    shown: RefCell<Vec<CommandRow>>,
    selected: Cell<usize>,
    provider: RefCell<Option<CommandProvider>>,
    activator: RefCell<Option<CommandActivator>>,
    /// Called when the field opens or closes, so a narrow bar can give it the whole row.
    on_active: RefCell<Option<CommandActiveHandler>>,
    active: Cell<bool>,
    /// What had the keyboard when Ctrl+K took it, given back on Escape.
    previous_focus: RefCell<Option<glib::WeakRef<gtk::Widget>>>,
    weak_self: RefCell<std::rc::Weak<CommandField>>,
}

impl CommandField {
    fn new() -> Rc<Self> {
        let entry = gtk::Entry::new();
        entry.add_css_class("okp-command-field");
        entry.set_placeholder_text(Some("Search or paste a link"));
        entry.set_icon_from_icon_name(
            gtk::EntryIconPosition::Primary,
            Some("okp-system-search-symbolic"),
        );
        entry.set_valign(gtk::Align::Center);
        entry.set_width_chars(8);
        entry.set_max_width_chars(8);
        entry.set_tooltip_text(Some(
            "Search History, Library or YouTube, or paste a link (Ctrl+K)",
        ));
        entry.update_property(&[gtk::accessible::Property::Label("Search or paste a link")]);

        let hint = gtk::Label::new(Some("Ctrl+K"));
        hint.add_css_class("okp-command-hint");
        hint.set_halign(gtk::Align::End);
        hint.set_valign(gtk::Align::Center);
        hint.set_margin_end(9);
        hint.set_can_target(false);

        let slot = gtk::Overlay::new();
        slot.set_valign(gtk::Align::Center);
        slot.set_child(Some(&entry));
        slot.add_overlay(&hint);

        let icon_button = gtk::Button::from_icon_name("okp-system-search-symbolic");
        icon_button.add_css_class("okp-topbar-icon");
        icon_button.set_has_frame(false);
        icon_button.set_valign(gtk::Align::Center);
        icon_button.set_tooltip_text(Some("Search or paste a link (Ctrl+K)"));
        icon_button.set_visible(false);

        let results = gtk::Box::new(gtk::Orientation::Vertical, 2);
        results.add_css_class("okp-cmdk-results");
        results.set_halign(gtk::Align::End);
        results.set_valign(gtk::Align::Start);
        results.set_visible(false);

        let field = Rc::new(Self {
            slot,
            entry,
            hint,
            icon_button,
            results,
            rows: RefCell::new(Vec::new()),
            shown: RefCell::new(Vec::new()),
            selected: Cell::new(0),
            provider: RefCell::new(None),
            activator: RefCell::new(None),
            on_active: RefCell::new(None),
            active: Cell::new(false),
            previous_focus: RefCell::new(None),
            weak_self: RefCell::new(std::rc::Weak::new()),
        });
        *field.weak_self.borrow_mut() = Rc::downgrade(&field);

        let weak = Rc::downgrade(&field);
        field.entry.connect_changed(move |entry| {
            let Some(field) = weak.upgrade() else {
                return;
            };
            field.sync_hint();
            if entry.has_focus() || !entry.text().is_empty() {
                field.refresh();
            }
        });
        let weak = Rc::downgrade(&field);
        field.entry.connect_activate(move |_| {
            if let Some(field) = weak.upgrade() {
                field.activate_selected();
            }
        });
        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(&field);
        focus.connect_enter(move |_| {
            if let Some(field) = weak.upgrade() {
                field.set_active(true);
                field.refresh();
            }
        });
        let weak = Rc::downgrade(&field);
        focus.connect_leave(move |_| {
            if let Some(field) = weak.upgrade() {
                field.close();
            }
        });
        field.entry.add_controller(focus);

        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(&field);
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(field) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            match key {
                gdk::Key::Down | gdk::Key::KP_Down => {
                    field.move_selection(1);
                    glib::Propagation::Stop
                }
                gdk::Key::Up | gdk::Key::KP_Up => {
                    field.move_selection(-1);
                    glib::Propagation::Stop
                }
                gdk::Key::Escape => {
                    field.dismiss();
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        field.entry.add_controller(keys);

        let weak = Rc::downgrade(&field);
        field.icon_button.connect_clicked(move |_| {
            if let Some(field) = weak.upgrade() {
                field.focus();
            }
        });
        field
    }

    pub(crate) fn set_provider(&self, provider: CommandProvider) {
        self.provider.replace(Some(provider));
    }

    pub(crate) fn set_activator(&self, activator: CommandActivator) {
        self.activator.replace(Some(activator));
    }

    pub(crate) fn set_on_active(&self, handler: Rc<dyn Fn(bool)>) {
        self.on_active.replace(Some(handler));
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.get()
    }

    /// Put the caret in the field: Ctrl+K, or a click on the field's icon.
    pub(crate) fn focus(&self) {
        let previous = self
            .entry
            .root()
            .and_then(|root| gtk::prelude::RootExt::focus(&root))
            .filter(|widget| {
                widget != self.entry.upcast_ref::<gtk::Widget>()
                    && !widget.is_ancestor(&self.entry)
                    && !widget.is_ancestor(&self.results)
            });
        if let Some(previous) = previous {
            self.previous_focus.replace(Some(previous.downgrade()));
        }
        self.set_active(true);
        self.entry.grab_focus();
        self.entry.select_region(0, -1);
    }

    fn set_active(&self, active: bool) {
        if self.active.replace(active) != active {
            let handler = self.on_active.borrow().clone();
            if let Some(handler) = handler {
                handler(active);
            }
        }
        self.sync_hint();
    }

    fn sync_hint(&self) {
        self.hint
            .set_visible(!self.active.get() && self.entry.text().is_empty());
    }

    /// Escape: clear the text, close the results and give the keyboard back to what had it
    /// before Ctrl+K, or to the window when that is gone.
    fn dismiss(&self) {
        self.entry.set_text("");
        self.close();
        let previous = self
            .previous_focus
            .take()
            .and_then(|weak| weak.upgrade())
            .filter(|widget| widget.is_mapped() && widget.is_sensitive() && widget.is_focusable());
        if let Some(previous) = previous
            && previous.grab_focus()
        {
            return;
        }
        if let Some(root) = self.entry.root().and_downcast::<gtk::Window>() {
            gtk::prelude::GtkWindowExt::set_focus(&root, gtk::Widget::NONE);
        }
    }

    fn close(&self) {
        self.results.set_visible(false);
        self.set_active(false);
    }

    /// Rebuild the results for the text in the field.
    fn refresh(&self) {
        let provider = self.provider.borrow().clone();
        let Some(provider) = provider else {
            return;
        };
        self.show(provider(self.entry.text().as_str()));
    }

    fn show(&self, rows: Vec<CommandRow>) {
        while let Some(child) = self.results.first_child() {
            self.results.remove(&child);
        }
        let mut buttons = Vec::with_capacity(rows.len());
        let mut group = "";
        for (index, row) in rows.iter().enumerate() {
            if row.group != group {
                group = row.group;
                if !group.is_empty() {
                    let heading = gtk::Label::new(Some(group));
                    heading.add_css_class("okp-cmdk-group");
                    heading.set_xalign(0.0);
                    self.results.append(&heading);
                }
            }
            let button = command_row_button(row);
            let weak = self.weak_self.borrow().clone();
            button.connect_clicked(move |_| {
                if let Some(field) = weak.upgrade() {
                    field.run(index);
                }
            });
            self.results.append(&button);
            buttons.push(button);
        }
        *self.rows.borrow_mut() = buttons;
        *self.shown.borrow_mut() = rows;
        self.select(0);
        self.results
            .set_visible(self.active.get() && !self.rows.borrow().is_empty());
        self.results.queue_resize();
    }

    /// Bring the results on screen up to date, and keep the one that is selected. The same results
    /// keep their buttons: one of them may be pressed just now.
    pub(crate) fn refresh_in_place(&self) {
        if !self.active.get() || self.entry.text().trim().is_empty() {
            return;
        }
        let provider = self.provider.borrow().clone();
        let Some(provider) = provider else {
            return;
        };
        let rows = provider(self.entry.text().as_str());
        let same = {
            let shown = self.shown.borrow();
            let same = |(row, shown): (&CommandRow, &CommandRow)| {
                row.action == shown.action && row.group == shown.group
            };
            rows.len() == shown.len() && rows.iter().zip(shown.iter()).all(same)
        };
        if same {
            let shown = self.shown.replace(rows);
            let (buttons, rows) = (self.rows.borrow(), self.shown.borrow());
            for ((button, row), before) in buttons.iter().zip(rows.iter()).zip(&shown) {
                if row != before {
                    button.set_child(Some(&command_row_content(row)));
                }
            }
            return;
        }
        let selected = self.selected.get();
        let selected = self
            .shown
            .borrow()
            .get(selected)
            .map(|row| row.action.clone());
        self.show(rows);
        let place = selected.and_then(|selected| {
            let shown = self.shown.borrow();
            shown.iter().position(|row| row.action == selected)
        });
        if let Some(place) = place {
            self.select(place);
        }
    }

    fn select(&self, index: usize) {
        let rows = self.rows.borrow();
        let index = index.min(rows.len().saturating_sub(1));
        self.selected.set(index);
        for (position, row) in rows.iter().enumerate() {
            if position == index {
                row.add_css_class("is-selected");
            } else {
                row.remove_css_class("is-selected");
            }
        }
    }

    pub(crate) fn move_selection(&self, delta: i32) {
        let count = self.rows.borrow().len() as i32;
        if count == 0 {
            return;
        }
        let next = (self.selected.get() as i32 + delta).rem_euclid(count);
        self.select(next as usize);
    }

    /// Enter: run the selected result, which is the first one until an arrow key moves it.
    fn activate_selected(&self) {
        let row = self.rows.borrow().get(self.selected.get()).cloned();
        if let Some(row) = row {
            row.emit_clicked();
        }
    }

    /// Run one result: the field empties, the keyboard goes back to the player.
    fn run(&self, index: usize) {
        let action = self.shown.borrow().get(index).map(|row| row.action.clone());
        let activator = self.activator.borrow().clone();
        self.previous_focus.take();
        self.entry.set_text("");
        self.close();
        if let Some(root) = self.entry.root().and_downcast::<gtk::Window>() {
            gtk::prelude::GtkWindowExt::set_focus(&root, gtk::Widget::NONE);
        }
        if let (Some(action), Some(activator)) = (action, activator) {
            activator(action);
        }
    }
}

fn command_row_button(row: &CommandRow) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-cmdk-row");
    button.set_has_frame(false);
    // The caret stays in the field while a result is clicked.
    button.set_focus_on_click(false);
    button.set_focusable(false);
    button.set_child(Some(&command_row_content(row)));
    button
}

fn command_row_content(row: &CommandRow) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    // A press is the button's, whose content may change before the release.
    content.set_can_target(false);
    content.append(&command_leading(&row.leading));
    let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    let title = gtk::Label::new(Some(&row.title));
    title.add_css_class("okp-cmdk-row-title");
    title.set_xalign(0.0);
    title.set_width_chars(1);
    title.set_ellipsize(pango::EllipsizeMode::End);
    text.append(&title);
    if !row.detail.is_empty() {
        let detail = gtk::Label::new(Some(&row.detail));
        detail.add_css_class("okp-cmdk-row-detail");
        detail.set_xalign(0.0);
        detail.set_width_chars(1);
        detail.set_ellipsize(pango::EllipsizeMode::End);
        text.append(&detail);
    }
    content.append(&text);
    if !row.hint.is_empty() {
        let hint = gtk::Label::new(Some(&row.hint));
        hint.add_css_class("okp-cmdk-row-hint");
        hint.set_valign(gtk::Align::Center);
        content.append(&hint);
    }
    content
}

/// The square in front of a result: an icon on a tile, a picture cropped to the square, or
/// an album cover. It never takes the row's free width, whatever the row holds.
fn command_leading(leading: &CommandLeading) -> gtk::Widget {
    let cell: gtk::Widget = match leading {
        CommandLeading::Icon(name) => {
            let tile = gtk::CenterBox::new();
            tile.add_css_class("okp-cmdk-row-icon");
            let icon = gtk::Image::from_icon_name(name);
            icon.set_pixel_size(16);
            tile.set_center_widget(Some(&icon));
            tile.upcast()
        }
        CommandLeading::Thumb(item, available) => {
            let thumb =
                crate::home_view::media_thumb(item, *available, COMMAND_LEADING, COMMAND_LEADING);
            thumb.add_css_class("okp-cmdk-row-thumb");
            thumb.upcast()
        }
        CommandLeading::Cover {
            texture,
            album,
            artist,
        } => crate::music_view::rounded_artwork(
            texture.as_ref(),
            album,
            artist.as_deref(),
            COMMAND_LEADING,
            "okp-cmdk-row-cover",
        )
        .upcast(),
    };
    cell.set_size_request(COMMAND_LEADING, COMMAND_LEADING);
    cell.set_halign(gtk::Align::Start);
    cell.set_valign(gtk::Align::Center);
    cell.set_hexpand(false);
    cell.set_vexpand(false);
    cell.set_can_target(false);
    cell
}

/// One row of the bar's menu: a label, an optional check mark and an optional key hint.
pub(crate) fn menu_row(label: &str, hint: &str, checkable: bool) -> (gtk::Button, gtk::Image) {
    let button = gtk::Button::new();
    button.add_css_class("okp-topbar-menu-row");
    button.set_has_frame(false);
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let check = gtk::Image::from_icon_name("okp-object-select-symbolic");
    check.add_css_class("okp-topbar-menu-check");
    check.set_pixel_size(13);
    check.set_opacity(0.0);
    check.set_visible(checkable);
    content.append(&check);
    let text = gtk::Label::new(Some(label));
    text.set_xalign(0.0);
    text.set_hexpand(true);
    content.append(&text);
    let key = gtk::Label::new(Some(hint));
    key.add_css_class("okp-topbar-menu-hint");
    key.set_visible(!hint.is_empty());
    content.append(&key);
    button.set_child(Some(&content));
    button.update_property(&[gtk::accessible::Property::Label(label)]);
    (button, check)
}

/// The key hint of a menu row, replaced when the bindings are read.
fn set_menu_row_hint(row: &gtk::Button, hint: &str) {
    let key = row
        .child()
        .and_then(|content| content.last_child())
        .and_downcast::<gtk::Label>();
    if let Some(key) = key {
        key.set_text(hint);
        key.set_visible(!hint.is_empty());
    }
}

/// Everything that is not a destination: opening, the private session, the pin, Settings.
pub(crate) struct MoreMenu {
    pub(crate) button: gtk::MenuButton,
    pub(crate) open_file: gtk::Button,
    pub(crate) open_url: gtk::Button,
    pub(crate) private: gtk::Button,
    private_check: gtk::Image,
    pub(crate) keep_on_top: gtk::Button,
    keep_on_top_check: gtk::Image,
    pub(crate) settings: gtk::Button,
    pub(crate) shortcuts: gtk::Button,
    pub(crate) feedback: gtk::Button,
    pub(crate) about: gtk::Button,
}

impl MoreMenu {
    fn new() -> Self {
        let button = gtk::MenuButton::new();
        button.add_css_class("okp-topbar-more");
        button.add_css_class("okp-topbar-control");
        button.set_has_frame(false);
        button.set_valign(gtk::Align::Center);
        button.set_tooltip_text(Some("More"));
        button.set_child(Some(&bar_glyph(BarGlyph::More, 16)));
        button.update_property(&[gtk::accessible::Property::Label("More")]);

        let popover = gtk::Popover::new();
        popover.add_css_class("okp-browse-popover");
        popover.set_has_arrow(false);
        popover.set_position(gtk::PositionType::Bottom);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        list.add_css_class("okp-topbar-menu");

        // The keys are filled in from the live bindings: see `MoreMenu::set_hints`.
        let (open_file, _) = menu_row("Open File…", "", true);
        let (open_url, _) = menu_row("Open URL…", "", true);
        let (private, private_check) = menu_row("Private session", "", true);
        let (keep_on_top, keep_on_top_check) = menu_row("Keep on top", "", true);
        let (settings, _) = menu_row("Settings…", "", true);
        let (shortcuts, _) = menu_row("Keyboard shortcuts", "", true);
        let (feedback, _) = menu_row("Send Feedback…", "Ctrl+Shift+B", true);
        let (about, _) = menu_row("About OK Player", "", true);
        for (index, row) in [
            &open_file,
            &open_url,
            &private,
            &keep_on_top,
            &settings,
            &shortcuts,
            &feedback,
            &about,
        ]
        .into_iter()
        .enumerate()
        {
            if index == 2 || index == 4 {
                list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            }
            let popover = popover.clone();
            row.connect_clicked(move |_| popover.popdown());
            list.append(row);
        }
        popover.set_child(Some(&list));
        button.set_popover(Some(&popover));

        Self {
            button,
            open_file,
            open_url,
            private,
            private_check,
            keep_on_top,
            keep_on_top_check,
            settings,
            shortcuts,
            feedback,
            about,
        }
    }

    /// The keys beside Open File, Open URL and Settings, as they are bound right now.
    pub(crate) fn set_hints(&self, open_file: &str, open_url: &str, settings: &str) {
        set_menu_row_hint(&self.open_file, open_file);
        set_menu_row_hint(&self.open_url, open_url);
        set_menu_row_hint(&self.settings, settings);
    }

    /// The two states the menu shows with a check mark.
    pub(crate) fn set_checks(&self, private_session: bool, keep_on_top: bool) {
        self.private_check
            .set_opacity(if private_session { 1.0 } else { 0.0 });
        self.keep_on_top_check
            .set_opacity(if keep_on_top { 1.0 } else { 0.0 });
    }

    pub(crate) fn set_private_check(&self, private_session: bool) {
        self.private_check
            .set_opacity(if private_session { 1.0 } else { 0.0 });
    }
}

pub(crate) struct TopBar {
    pub(crate) bar: gtk::Box,
    tabs: gtk::Box,
    pub(crate) tab_buttons: Vec<(IdlePage, gtk::Button)>,
    fold: gtk::MenuButton,
    fold_label: gtk::Label,
    pub(crate) fold_items: Vec<(IdlePage, gtk::Button)>,
    pub(crate) private_chip: gtk::Button,
    private_label: gtk::Label,
    pub(crate) chip: NowChip,
    pub(crate) command: Rc<CommandField>,
    pub(crate) feedback_button: gtk::Button,
    feedback_label: gtk::Label,
    pub(crate) more: MoreMenu,
    left: gtk::Box,
    centre: gtk::Box,
}

impl TopBar {
    pub(crate) fn new(window: &gtk::ApplicationWindow) -> Self {
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        bar.add_css_class("okp-topbar");
        bar.set_hexpand(true);
        bar.set_halign(gtk::Align::Fill);
        bar.set_valign(gtk::Align::Start);
        bar.set_size_request(-1, okp_core::shell_layout::TOP_BAR_HEIGHT);

        let layout = gtk::CenterBox::new();
        layout.set_hexpand(true);
        bar.append(&layout);

        let left = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        left.set_valign(gtk::Align::Center);

        let tabs = gtk::Box::new(gtk::Orientation::Horizontal, 18);
        tabs.add_css_class("okp-topbar-tabs");
        let mut tab_buttons = Vec::with_capacity(TABS.len());
        for (page, label) in TABS {
            let tab = gtk::Button::with_label(label);
            tab.add_css_class("okp-topbar-tab");
            tab.set_has_frame(false);
            tab.set_valign(gtk::Align::Center);
            tabs.append(&tab);
            tab_buttons.push((page, tab));
        }
        left.append(&tabs);

        // Narrow windows: the current tab's name with a chevron opens the same destinations.
        let fold = gtk::MenuButton::new();
        fold.add_css_class("okp-topbar-fold");
        fold.set_has_frame(false);
        fold.set_valign(gtk::Align::Center);
        fold.set_visible(false);
        let fold_inner = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        let fold_label = gtk::Label::new(Some("Home"));
        fold_inner.append(&fold_label);
        let chevron = gtk::Image::from_icon_name("okp-pan-down-symbolic");
        chevron.set_pixel_size(12);
        fold_inner.append(&chevron);
        fold.set_child(Some(&fold_inner));
        let fold_popover = gtk::Popover::new();
        fold_popover.add_css_class("okp-browse-popover");
        fold_popover.set_has_arrow(false);
        let fold_list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        fold_list.add_css_class("okp-topbar-menu");
        let mut fold_items = Vec::with_capacity(TABS.len());
        for (page, label) in TABS {
            let (item, _) = menu_row(label, "", false);
            let popover = fold_popover.clone();
            item.connect_clicked(move |_| popover.popdown());
            fold_list.append(&item);
            fold_items.push((page, item));
        }
        fold_popover.set_child(Some(&fold_list));
        fold.set_popover(Some(&fold_popover));
        left.append(&fold);

        // A state, shown as a state: present only while the session is private.
        let private_chip = gtk::Button::new();
        private_chip.add_css_class("okp-topbar-private");
        private_chip.set_has_frame(false);
        private_chip.set_valign(gtk::Align::Center);
        private_chip.set_tooltip_text(Some(
            "Private session: nothing new is added to History. Click to end it.",
        ));
        let private_inner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        private_inner.append(&bar_glyph(BarGlyph::EyeSlash, 15));
        let private_label = gtk::Label::new(Some("Private"));
        private_inner.append(&private_label);
        private_chip.set_child(Some(&private_inner));
        private_chip.update_property(&[gtk::accessible::Property::Label("Private session")]);
        private_chip.set_visible(false);
        left.append(&private_chip);
        layout.set_start_widget(Some(&left));

        let centre = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        centre.set_valign(gtk::Align::Center);
        // The chip never touches the chips and buttons on either side of it.
        centre.set_margin_start(8);
        centre.set_margin_end(8);
        let chip = NowChip::new();
        centre.append(&chip.root);
        layout.set_center_widget(Some(&centre));

        let right = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        right.set_valign(gtk::Align::Center);
        let command = CommandField::new();
        // The field and its folded icon share one geometry plane. Otherwise a resize
        // leaves the hidden field's last rectangle at the old width in diagnostics.
        let search = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        search.add_css_class("okp-topbar-control");
        search.set_valign(gtk::Align::Center);
        search.append(&command.slot);
        search.append(&command.icon_button);
        right.append(&search);
        let feedback_button = gtk::Button::new();
        feedback_button.add_css_class("okp-topbar-feedback");
        feedback_button.set_has_frame(false);
        feedback_button.set_valign(gtk::Align::Center);
        feedback_button.set_tooltip_text(Some("Send Feedback (Ctrl+Shift+B)"));
        feedback_button.update_property(&[gtk::accessible::Property::Label("Send Feedback")]);
        let feedback_inner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        feedback_inner.append(&bar_glyph(BarGlyph::Feedback, 15));
        let feedback_label = gtk::Label::new(Some("Feedback"));
        feedback_inner.append(&feedback_label);
        feedback_button.set_child(Some(&feedback_inner));
        right.append(&feedback_button);
        let more = MoreMenu::new();
        right.append(&more.button);

        // Window buttons only where the desktop leaves them to the application.
        let window_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        window_buttons.add_css_class("okp-topbar-window-buttons");
        window_buttons.set_valign(gtk::Align::Center);
        let buttons = window_frame::application_window_buttons();
        if buttons.minimize {
            let minimize = player_window_control(WindowControlKind::Minimize, "Minimize");
            let target = window.clone();
            minimize.connect_clicked(move |_| target.minimize());
            window_buttons.append(&minimize);
        }
        if buttons.maximize {
            let maximize = player_window_control(WindowControlKind::Maximize, "Maximize");
            sync_player_maximize_icon(&maximize, window);
            let target = window.clone();
            maximize.connect_clicked(move |_| {
                if target.is_maximized() {
                    target.unmaximize();
                } else {
                    target.maximize();
                }
            });
            let icon_button = maximize.clone();
            window.connect_maximized_notify(move |window| {
                sync_player_maximize_icon(&icon_button, window);
            });
            window_buttons.append(&maximize);
        }
        if buttons.close {
            let close = player_window_control(WindowControlKind::Close, "Close");
            close.add_css_class("okp-player-window-close");
            let target = window.clone();
            close.connect_clicked(move |_| target.close());
            window_buttons.append(&close);
        }
        window_buttons.set_visible(buttons.count() > 0 && !window.is_fullscreen());
        if buttons.count() > 0 {
            let group = window_buttons.clone();
            window.connect_notify_local(Some("fullscreened"), move |window, _| {
                group.set_visible(!window.is_fullscreen());
            });
            right.append(&window_buttons);
        }
        layout.set_end_widget(Some(&right));

        Self {
            bar,
            tabs,
            tab_buttons,
            fold,
            fold_label,
            fold_items,
            private_chip,
            private_label,
            chip,
            command,
            feedback_button,
            feedback_label,
            more,
            left,
            centre,
        }
    }

    /// Mark the tab of `page` and fold or unfold the bar for a window `width` wide.
    pub(crate) fn sync(&self, page: IdlePage, width: i32, private_session: bool) {
        let current = tab_of(page);
        // Leave space for all three window controls beside a parked video.
        let tight = width < 460
            || (private_session
                && self.chip.is_shown()
                && ((640..700).contains(&width) || (900..990).contains(&width)));
        if tight {
            self.bar.add_css_class("is-tight");
        } else {
            self.bar.remove_css_class("is-tight");
        }
        self.left.set_spacing(if tight { 4 } else { 12 });
        self.centre.set_margin_start(if tight { 4 } else { 8 });
        self.centre.set_margin_end(if tight { 4 } else { 8 });
        self.tabs
            .set_spacing(if width < 900 || tight { 12 } else { 18 });
        let mut current_label = "Home";
        for ((tab_page, tab), (_, label)) in self.tab_buttons.iter().zip(TABS) {
            if *tab_page == current {
                tab.add_css_class("is-selected");
                current_label = label;
            } else {
                tab.remove_css_class("is-selected");
            }
        }
        if self.fold_label.text() != current_label {
            self.fold_label.set_text(current_label);
        }
        let commanding = self.command.is_active();
        let folded = okp_core::shell_layout::top_bar_tabs_fold(width);
        let field_width =
            okp_core::shell_layout::top_bar_command_width(width, self.chip.is_shown());
        // Who gives way when both state chips are up in a narrow window.
        let room =
            okp_core::shell_layout::top_bar_room(width, self.chip.is_shown(), private_session);
        self.chip.set_room(room);
        self.private_label.set_visible(room.private_label);
        if room.private_label {
            self.private_chip.remove_css_class("is-glyph");
        } else {
            self.private_chip.add_css_class("is-glyph");
        }
        // A field with no room of its own takes the row while it is in use.
        let takeover = commanding && field_width == 0;
        self.tabs.set_visible(!folded && !takeover);
        self.fold.set_visible(folded && !takeover);
        self.private_chip.set_visible(private_session && !takeover);
        self.centre.set_visible(!takeover);
        self.left.set_visible(!takeover);
        self.command.slot.set_visible(field_width > 0 || takeover);
        self.command
            .icon_button
            .set_visible(field_width == 0 && !takeover);
        let show_feedback = !takeover
            && !tight
            && if self.chip.is_shown() {
                width >= 960
            } else {
                width >= 520
            };
        let show_feedback_label = show_feedback
            && if self.chip.is_shown() {
                width >= 1040
            } else {
                width >= 760
            };
        self.feedback_button.set_visible(show_feedback);
        self.feedback_label.set_visible(show_feedback_label);
        if show_feedback_label {
            self.feedback_button.remove_css_class("is-glyph");
        } else {
            self.feedback_button.add_css_class("is-glyph");
        }
        self.command.slot.set_hexpand(takeover);
        let request = if takeover { -1 } else { field_width };
        if self.command.slot.width_request() != request {
            self.command.slot.set_size_request(request, -1);
            self.command
                .entry
                .set_placeholder_text(Some(if request == 180 {
                    "Search"
                } else {
                    "Search or paste a link"
                }));
        }
        if width < 700 {
            self.bar.add_css_class("is-narrow");
        } else {
            self.bar.remove_css_class("is-narrow");
        }
        let results_width = (width - 24).min(420);
        if self.command.results.width_request() != results_width {
            self.command.results.set_size_request(results_width, -1);
        }
    }

    /// Where the bar sits: transparent over the Home lead, on the surface elsewhere, with a
    /// hairline only while content is scrolled under it.
    pub(crate) fn set_backdrop(&self, over_lead: bool, scrolled: bool) {
        for (class, on) in [
            ("is-over-lead", over_lead && !scrolled),
            ("is-scrolled", scrolled),
        ] {
            if on {
                self.bar.add_css_class(class);
            } else {
                self.bar.remove_css_class(class);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chip_counts_down_and_falls_back_to_the_position() {
        assert_eq!(chip_time(60.0, 180.0), "\u{2212}2:00");
        assert_eq!(chip_time(0.0, 5400.0), "\u{2212}1:30:00");
        // Past the end never shows a negative remainder.
        assert_eq!(chip_time(200.0, 180.0), "\u{2212}0:00");
        // A live stream has no length to count down from.
        assert_eq!(chip_time(75.0, 0.0), "1:15");
    }

    #[test]
    fn now_playing_belongs_to_the_music_tab() {
        assert_eq!(tab_of(IdlePage::NowPlaying), IdlePage::Music);
        for (page, _) in TABS {
            assert_eq!(tab_of(page), page);
        }
        assert_eq!(
            TABS.map(|(_, label)| label),
            ["Home", "YouTube", "Library", "Music", "History"]
        );
    }
}
