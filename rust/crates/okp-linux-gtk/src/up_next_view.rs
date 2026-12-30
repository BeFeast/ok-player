//! The Up Next side panel as a virtualized list (#1035).
//!
//! The queue used to be one `GtkListBox` row per playlist item, rebuilt on every playlist
//! change: a 5,000-file folder meant 5,000 rows (and their accessibility objects) built and
//! laid out on the main loop. The panel is now a `GtkListView` over a `gio::ListStore` of
//! [`UpNextEntry`] values: GTK creates row widgets only for what is on screen, and a
//! playlist change splices only the entries that differ.
//!
//! The entries are a projection of [`QueueView::project`] from okp-session; this module only
//! lays them out. Row widgets keep the CSS classes, tooltips and actions of the former list
//! box rows, set on the list view's own `row` node so the side panel stylesheet applies
//! unchanged.

use std::ops::Range;

use gtk::gio;
use okp_session::queue::{QueueRow, QueueRowState, QueueView};

use super::*;

/// One row of the Up Next list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum UpNextEntry {
    /// The pinned now-playing card at the top of the panel.
    Pinned { item: PlaylistItem, row: QueueRow },
    /// The section heading, e.g. `FROM THIS FOLDER · 5000`.
    Heading(String),
    /// The "Add files to queue" affordance of a short queue.
    AddFiles,
    /// One playlist item.
    Item {
        item: PlaylistItem,
        row: QueueRow,
        /// The item is not the last one, so "Move down" applies.
        can_move_down: bool,
        /// The queue has more than one item, so "Remove" and "Clear queue" can apply.
        has_peers: bool,
    },
}

impl UpNextEntry {
    /// What activating the row does, through the panel's shared action dispatch.
    pub(crate) fn action(&self) -> SidePanelAction {
        match self {
            Self::Item { row, .. } if row.state != QueueRowState::Current => {
                SidePanelAction::Playlist(row.index)
            }
            Self::AddFiles => SidePanelAction::AddFiles,
            _ => SidePanelAction::None,
        }
    }

    pub(crate) fn is_activatable(&self) -> bool {
        !matches!(self.action(), SidePanelAction::None)
    }

    /// Text a screen reader announces for the row.
    pub(crate) fn accessible_label(&self) -> String {
        match self {
            Self::Pinned { row, .. } => format!("{}, now playing", row.title),
            Self::Heading(text) => text.clone(),
            Self::AddFiles => "Add files to queue".to_owned(),
            Self::Item { row, .. } if row.reason_beside_title().is_some() => {
                let reason = row.reason_beside_title().unwrap_or_default();
                format!("{}, {reason}", row.title)
            }
            Self::Item { row, .. } => match row.state {
                QueueRowState::Current => format!("{}, now playing", row.title),
                QueueRowState::Next => format!("{}, next", row.title),
                QueueRowState::Behind => format!("{}, played", row.title),
                QueueRowState::Upcoming => row.title.clone(),
            },
        }
    }

    fn row_classes(&self) -> Vec<&'static str> {
        match self {
            Self::Pinned { row, .. } => {
                let mut classes = vec!["okp-now-playing-pinned-row"];
                if row.state == QueueRowState::Current {
                    classes.push("is-current");
                }
                classes
            }
            Self::Heading(_) => vec!["okp-panel-heading-row"],
            Self::AddFiles => vec!["okp-up-next-row", "okp-add-files-row"],
            Self::Item { row, .. } => match row.state {
                QueueRowState::Current => vec!["okp-up-next-row", "is-current"],
                // Already played this session — dimmed so the eye lands on what is next.
                QueueRowState::Behind => vec!["okp-up-next-row", "is-behind"],
                QueueRowState::Next | QueueRowState::Upcoming => vec!["okp-up-next-row"],
            },
        }
    }

    fn tooltip(&self) -> Option<String> {
        match self {
            Self::Pinned { item, .. } | Self::Item { item, .. } => Some(item.display_location()),
            Self::AddFiles => Some("Append local media files to Up Next".to_owned()),
            Self::Heading(_) => None,
        }
    }
}

/// Every CSS class [`UpNextEntry::row_classes`] or a drag can put on a recycled row.
const UP_NEXT_ROW_CLASSES: &[&str] = &[
    "okp-up-next-row",
    "okp-add-files-row",
    "okp-now-playing-pinned-row",
    "okp-panel-heading-row",
    "is-current",
    "is-behind",
    "is-drop-target",
];

/// Marks a list view row whose drop target is already installed (rows are recycled).
const WIRED_ROW_NAME: &str = "okp-up-next-row";

/// Project the shared queue into Up Next rows: the section heading and one row per item,
/// or, for a single item with no list, the pinned now-playing card and "Add files".
pub(crate) fn up_next_entries(snapshot: &SidePanelSnapshot) -> Vec<UpNextEntry> {
    let current_index = snapshot.queue_current.or_else(|| {
        snapshot.playlist.iter().position(|item| {
            item.is_current(
                snapshot.current_file.as_deref(),
                snapshot.current_url.as_deref(),
            )
        })
    });
    let queue = snapshot.titled_queue.clone().unwrap_or_else(|| {
        QueueView::project(
            &snapshot.playlist,
            current_index,
            snapshot.queue_next,
            snapshot.current_title.as_deref(),
            false,
        )
    });
    let mut entries = Vec::with_capacity(queue.rows.len() + 2);
    // The card says what is playing where there is no list to say it: a queue of one. A
    // list names the playing item once, by its own row with the NOW badge, however long it
    // is (a card above it would repeat the first row); the drawer scrolls that row into
    // view when it opens, as a music queue does.
    let pinned = if queue.heading.is_none() && !queue.rows.is_empty() {
        Some(queue.current_index.unwrap_or(0))
    } else {
        None
    };
    if let Some(index) = pinned {
        entries.push(UpNextEntry::Pinned {
            item: snapshot.playlist[index].clone(),
            row: queue.rows[index].clone(),
        });
    }

    let Some(heading) = queue.heading else {
        entries.push(UpNextEntry::AddFiles);
        return entries;
    };
    entries.push(UpNextEntry::Heading(heading));

    let len = queue.rows.len();
    entries.extend(queue.rows.into_iter().map(|row| UpNextEntry::Item {
        item: snapshot.playlist[row.index].clone(),
        can_move_down: row.index + 1 < len,
        has_peers: len > 1,
        row,
    }));
    entries
}

/// Position of the now-playing queue row (not the pinned card) among `entries`.
pub(crate) fn current_entry_position(entries: &[UpNextEntry]) -> Option<usize> {
    entries.iter().position(|entry| {
        matches!(entry, UpNextEntry::Item { row, .. } if row.state == QueueRowState::Current)
    })
}

/// One `items-changed` edit: replace `removed` entries at `position` with `new[added]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EntrySplice {
    pub(crate) position: usize,
    pub(crate) removed: usize,
    pub(crate) added: Range<usize>,
}

/// Above this many separate runs of changed rows, one splice over the whole changed span
/// is cheaper than many small `items-changed` emissions.
const MAX_SPLICE_RUNS: usize = 32;

/// The edits that turn `old` into `new`, applied in order. Unchanged leading and trailing
/// entries are never touched; within the changed span, entries are compared position by
/// position, so in-place changes (a NOW/NEXT move, a renamed title, the heading count)
/// become one small splice per changed run and a grown or shrunk queue adds or removes
/// only its tail. The list keeps its other rows and its scroll position.
pub(crate) fn entry_splices(old: &[UpNextEntry], new: &[UpNextEntry]) -> Vec<EntrySplice> {
    let prefix = old
        .iter()
        .zip(new)
        .take_while(|(old, new)| old == new)
        .count();
    let max_suffix = old.len().min(new.len()) - prefix;
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(max_suffix)
        .take_while(|(old, new)| old == new)
        .count();
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    if prefix == old_end && prefix == new_end {
        return Vec::new();
    }

    let whole = EntrySplice {
        position: prefix,
        removed: old_end - prefix,
        added: prefix..new_end,
    };
    let common_end = old_end.min(new_end);

    /// Append an edit, merging it into the previous run when they touch. `false` when
    /// that would exceed [`MAX_SPLICE_RUNS`].
    fn extend(
        runs: &mut Vec<EntrySplice>,
        position: usize,
        removed: usize,
        added: Range<usize>,
    ) -> bool {
        if let Some(run) = runs.last_mut()
            && run.added.end == position
        {
            run.removed += removed;
            run.added.end = added.end;
            return true;
        }
        if runs.len() == MAX_SPLICE_RUNS {
            return false;
        }
        runs.push(EntrySplice {
            position,
            removed,
            added,
        });
        true
    }

    let mut runs: Vec<EntrySplice> = Vec::new();
    for index in prefix..common_end {
        if old[index] != new[index] && !extend(&mut runs, index, 1, index..index + 1) {
            return vec![whole];
        }
    }
    if (old_end > common_end || new_end > common_end)
        && !extend(
            &mut runs,
            common_end,
            old_end - common_end,
            common_end..new_end,
        )
    {
        return vec![whole];
    }
    runs
}

/// The Up Next list view, its model and the entries the model holds.
pub(crate) struct UpNextList {
    pub(crate) scroller: gtk::ScrolledWindow,
    pub(crate) view: gtk::ListView,
    store: gio::ListStore,
    entries: RefCell<Vec<UpNextEntry>>,
    // The row a scroll was asked for and not yet applied (see `scroll_to`).
    pending_scroll: Rc<Cell<Option<u32>>>,
}

impl UpNextList {
    pub(crate) fn new(state: &Rc<RefCell<PlayerState>>) -> Self {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, object| {
            let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            // A stable slot: bind swaps its content, so the row node GTK recycles keeps
            // one child and the drop target installed on it.
            let slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            slot.set_hexpand(true);
            list_item.set_child(Some(&slot));
        });
        let bind_state = Rc::clone(state);
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            bind_up_next_row(list_item, &bind_state);
        });
        factory.connect_unbind(|_, object| {
            let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            if let Some(slot) = list_item.child().and_downcast::<gtk::Box>() {
                while let Some(child) = slot.first_child() {
                    slot.remove(&child);
                }
                if let Some(row) = slot.parent() {
                    for class in UP_NEXT_ROW_CLASSES {
                        row.remove_css_class(class);
                    }
                }
            }
        });

        let selection = gtk::NoSelection::new(Some(store.clone()));
        let view = gtk::ListView::new(Some(selection), Some(factory));
        view.add_css_class("okp-up-next-list");
        // Rows activate on a single click, as the list box rows did.
        view.set_single_click_activate(true);

        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_child(Some(&view));
        scroller.set_vexpand(true);

        Self {
            scroller,
            view,
            store,
            entries: RefCell::new(Vec::new()),
            pending_scroll: Rc::new(Cell::new(None)),
        }
    }

    /// Replace the rows with `entries`, splicing only what changed. Returns how many rows
    /// were removed plus added.
    pub(crate) fn set_entries(&self, entries: Vec<UpNextEntry>) -> usize {
        let splices = entry_splices(&self.entries.borrow(), &entries);
        if splices.is_empty() {
            return 0;
        }
        // Rows outside the splices keep their items, so GTK keeps its scroll anchor.
        let mut touched = 0;
        for splice in &splices {
            let added = entries[splice.added.clone()]
                .iter()
                .cloned()
                .map(glib::BoxedAnyObject::new)
                .collect::<Vec<_>>();
            touched += splice.removed + added.len();
            self.store
                .splice(splice.position as u32, splice.removed as u32, &added);
        }
        self.entries.replace(entries);
        touched
    }

    pub(crate) fn clear(&self) {
        // A scroll asked for the old rows must not land on the next queue.
        self.pending_scroll.set(None);
        self.store.remove_all();
        self.entries.borrow_mut().clear();
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.borrow().len()
    }

    #[cfg(test)]
    pub(crate) fn entry(&self, position: usize) -> Option<UpNextEntry> {
        self.entries.borrow().get(position).cloned()
    }

    pub(crate) fn current_position(&self) -> Option<usize> {
        current_entry_position(&self.entries.borrow())
    }

    /// Bring the row at `position` into view (the least scrolling that shows it).
    ///
    /// GTK applies `list.scroll-to-item` against the view's current allocation: asked while
    /// the page is hidden or just shown, before the view has been laid out, it leaves the
    /// view showing only the first row. So the scroll waits for a frame in which the view
    /// is mapped and allocated; a newer request replaces a pending one.
    pub(crate) fn scroll_to(&self, position: usize) {
        let Ok(position) = u32::try_from(position) else {
            return;
        };
        if position as usize >= self.len() {
            return;
        }
        if self.pending_scroll.replace(Some(position)).is_some() {
            return; // the frame callback already waiting applies the newest position
        }
        let pending = Rc::clone(&self.pending_scroll);
        let frames = Cell::new(0_u32);
        self.view.add_tick_callback(move |view, _| {
            frames.set(frames.get() + 1);
            // The first frame after mapping lays the view out; scroll on the next one.
            if frames.get() < 2 || view.height() <= 0 {
                return glib::ControlFlow::Continue;
            }
            if let Some(position) = pending.take()
                && view.model().is_some_and(|model| position < model.n_items())
            {
                let _ = view.activate_action("list.scroll-to-item", Some(&position.to_variant()));
            }
            glib::ControlFlow::Break
        });
    }
}

/// The entry a list view row shows, read from its model item.
pub(crate) fn list_item_entry(list_item: &gtk::ListItem) -> Option<UpNextEntry> {
    let boxed = list_item.item().and_downcast::<glib::BoxedAnyObject>()?;
    let entry = boxed.try_borrow::<UpNextEntry>().ok()?.clone();
    Some(entry)
}

/// The entry at `position` of a list view model built by [`UpNextList`].
pub(crate) fn model_entry(model: &impl IsA<gio::ListModel>, position: u32) -> Option<UpNextEntry> {
    let boxed = model
        .item(position)
        .and_downcast::<glib::BoxedAnyObject>()?;
    let entry = boxed.try_borrow::<UpNextEntry>().ok()?.clone();
    Some(entry)
}

fn bind_up_next_row(list_item: &gtk::ListItem, state: &Rc<RefCell<PlayerState>>) {
    let Some(entry) = list_item_entry(list_item) else {
        return;
    };
    let Some(slot) = list_item.child().and_downcast::<gtk::Box>() else {
        return;
    };
    while let Some(child) = slot.first_child() {
        slot.remove(&child);
    }
    list_item.set_activatable(entry.is_activatable());
    list_item.set_selectable(false);

    let content: gtk::Widget = match &entry {
        UpNextEntry::Pinned { item, row } => now_playing_pinned_content(item, row).upcast(),
        UpNextEntry::Heading(text) => heading_content(text).upcast(),
        UpNextEntry::AddFiles => add_files_content().upcast(),
        UpNextEntry::Item {
            item,
            row,
            can_move_down,
            has_peers,
        } => playlist_row_content(item, row, *can_move_down, *has_peers, state).upcast(),
    };
    slot.append(&content);

    // The list view's own `row` node carries the classes, so the stylesheet written for
    // `.okp-up-next-list row.…` styles these rows exactly as it styled the list box rows.
    let Some(row) = slot.parent() else {
        return;
    };
    for class in UP_NEXT_ROW_CLASSES {
        row.remove_css_class(class);
    }
    for class in entry.row_classes() {
        row.add_css_class(class);
    }
    row.set_tooltip_text(entry.tooltip().as_deref());
    row.update_property(&[gtk::accessible::Property::Label(&entry.accessible_label())]);
    if row.widget_name() != WIRED_ROW_NAME {
        row.set_widget_name(WIRED_ROW_NAME);
        connect_row_drop_target(&row, list_item, Rc::clone(state));
    }
}

/// Dropping a dragged queue row onto this row moves it before or after this row. The row
/// node is recycled, so the target index is read from the bound item at drop time.
fn connect_row_drop_target(
    row: &gtk::Widget,
    list_item: &gtk::ListItem,
    state: Rc<RefCell<PlayerState>>,
) {
    let drop = gtk::DropTarget::new(u32::static_type(), gdk::DragAction::MOVE);
    let accepts = |item: &glib::WeakRef<gtk::ListItem>| {
        item.upgrade()
            .and_then(|item| list_item_entry(&item))
            .is_some_and(|entry| matches!(entry, UpNextEntry::Item { .. }))
    };
    let enter_item = list_item.downgrade();
    let enter_row = row.clone();
    drop.connect_enter(move |_, _, _| {
        if !accepts(&enter_item) {
            return gdk::DragAction::empty();
        }
        enter_row.add_css_class("is-drop-target");
        gdk::DragAction::MOVE
    });
    let leave_row = row.clone();
    drop.connect_leave(move |_| {
        leave_row.remove_css_class("is-drop-target");
    });
    let drop_item = list_item.downgrade();
    let drop_row = row.clone();
    drop.connect_drop(move |_, value, _, y| {
        drop_row.remove_css_class("is-drop-target");
        let Ok(source_index) = value.get::<u32>() else {
            return false;
        };
        let Some(UpNextEntry::Item { row: target, .. }) =
            drop_item.upgrade().and_then(|item| list_item_entry(&item))
        else {
            return false;
        };
        let drop_after = y >= f64::from(drop_row.allocated_height()) / 2.0;
        let Some(target_index) =
            Playlist::drop_target_index(source_index as usize, target.index, drop_after)
        else {
            return false;
        };
        move_playlist_item(&state, source_index as usize, target_index)
    });
    row.add_controller(drop);
}

/// The pinned now-playing card at the top of the queue. It mirrors the queue's current row
/// (source icon + ellipsizing title) without the reorder / remove controls, so the lone
/// entry of a short queue reads as a calm pinned card instead of a row of greyed controls.
fn now_playing_pinned_content(item: &PlaylistItem, entry: &QueueRow) -> gtk::Box {
    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row_box.set_hexpand(true);

    let thumbnail = gtk::Box::new(gtk::Orientation::Vertical, 0);
    thumbnail.add_css_class("okp-now-playing-thumb");
    thumbnail.set_size_request(54, 34);
    thumbnail.set_valign(gtk::Align::Center);
    let icon = playlist_row_icon(item);
    icon.set_pixel_size(14);
    icon.set_hexpand(true);
    icon.set_vexpand(true);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
    thumbnail.append(&icon);

    let labels = gtk::Box::new(gtk::Orientation::Vertical, 1);
    labels.set_hexpand(true);
    labels.set_valign(gtk::Align::Center);
    let title = gtk::Label::new(Some(okp_core::shell_layout::presentation_title(
        &entry.title,
    )));
    title.add_css_class("okp-now-playing-title");
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_ellipsize(pango::EllipsizeMode::End);
    let state = gtk::Label::new(Some("Now playing"));
    state.add_css_class("okp-now-playing-state");
    state.set_xalign(0.0);
    labels.append(&title);
    labels.append(&state);

    row_box.append(&thumbnail);
    row_box.append(&labels);
    row_box
}

fn heading_content(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(&okp_core::shell_layout::sentence_case(text)));
    label.add_css_class("okp-panel-heading");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label
}

/// The "Add files to queue" affordance of the short-queue state. Activation is dispatched
/// through [`SidePanelAction::AddFiles`] by the list's activate handler.
fn add_files_content() -> gtk::Box {
    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row_box.set_hexpand(true);

    let icon = gtk::Image::from_icon_name("okp-list-add-symbolic");
    icon.add_css_class("okp-add-files-icon");
    icon.set_pixel_size(16);
    icon.set_valign(gtk::Align::Center);

    let label = gtk::Label::new(Some("Add files to queue"));
    label.add_css_class("okp-up-next-file");
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(pango::EllipsizeMode::End);

    row_box.append(&icon);
    row_box.append(&label);
    row_box
}

pub(crate) fn playlist_row_content(
    item: &PlaylistItem,
    entry: &QueueRow,
    can_move_down: bool,
    has_peers: bool,
    state: &Rc<RefCell<PlayerState>>,
) -> gtk::Box {
    let index = entry.index;
    let is_current = entry.state == QueueRowState::Current;
    let is_next = entry.state == QueueRowState::Next;
    let is_behind = entry.state == QueueRowState::Behind;

    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row_box.set_hexpand(true);

    // A fixed-width lane keeps the now/next badge or queue number in a single
    // column so the titles line up down the list. The number and check mark expand to
    // centre themselves inside the lane; GTK would propagate that expand flag to the
    // lane and widen it on those rows only, so the lane opts out explicitly (#1037).
    let lane = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    lane.add_css_class("okp-up-next-lane");
    lane.set_hexpand(false);
    lane.set_halign(gtk::Align::Start);
    lane.set_valign(gtk::Align::Center);
    if is_current {
        lane.append(&now_playing_badge("Now"));
    } else if is_next {
        lane.append(&up_next_badge("Next"));
    } else if is_behind {
        let watched = gtk::Image::from_icon_name("okp-object-select-symbolic");
        watched.add_css_class("okp-up-next-watched-icon");
        watched.set_pixel_size(13);
        watched.set_hexpand(true);
        watched.set_halign(gtk::Align::Center);
        lane.append(&watched);
    } else {
        let number = gtk::Label::new(Some(&format!("{}", index + 1)));
        number.add_css_class("okp-up-next-index");
        number.set_xalign(0.5);
        number.set_hexpand(true);
        lane.append(&number);
    }

    let icon = playlist_row_icon(item);

    // The title as the top strip names it: a file is not introduced by its extension.
    let title = gtk::Label::new(Some(okp_core::shell_layout::presentation_title(
        &entry.title,
    )));
    title.add_css_class("okp-up-next-file");
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_ellipsize(pango::EllipsizeMode::End);
    let labels = gtk::Box::new(gtk::Orientation::Vertical, 1);
    labels.set_hexpand(true);
    labels.set_valign(gtk::Align::Center);
    labels.append(&title);
    if let Some(reason) = entry.reason_beside_title() {
        let reason = gtk::Label::new(Some(reason));
        reason.add_css_class("caption");
        reason.add_css_class("dim-label");
        reason.set_xalign(0.0);
        reason.set_ellipsize(pango::EllipsizeMode::End);
        labels.append(&reason);
    }

    let drag_handle = playlist_drag_handle();
    let drag = gtk::DragSource::builder()
        .actions(gdk::DragAction::MOVE)
        .build();
    drag.connect_prepare(move |_, _, _| {
        Some(gdk::ContentProvider::for_value(&(index as u32).to_value()))
    });
    drag_handle.add_controller(drag);

    let actions = playlist_actions_menu(entry, can_move_down, has_peers, Rc::clone(state));

    row_box.append(&drag_handle);
    row_box.append(&lane);
    row_box.append(&icon);
    row_box.append(&labels);
    row_box.append(&actions);
    row_box
}

/// The row's "…" menu. Its popover is built when it first opens, so scrolling through a
/// long queue binds a button per visible row rather than a whole menu.
fn playlist_actions_menu(
    entry: &QueueRow,
    can_move_down: bool,
    has_peers: bool,
    state: Rc<RefCell<PlayerState>>,
) -> gtk::MenuButton {
    let menu = gtk::MenuButton::builder()
        .icon_name("okp-view-more-symbolic")
        .build();
    menu.add_css_class("okp-up-next-actions-menu");
    menu.set_has_frame(false);
    menu.set_tooltip_text(Some("Queue actions"));
    let entry = entry.clone();
    menu.set_create_popup_func(move |menu| {
        if menu.popover().is_none() {
            let popover = playlist_actions_popover(&entry, can_move_down, has_peers, &state);
            menu.set_popover(Some(&popover));
        }
    });
    menu
}

pub(crate) fn playlist_actions_popover(
    entry: &QueueRow,
    can_move_down: bool,
    has_peers: bool,
    state: &Rc<RefCell<PlayerState>>,
) -> gtk::Popover {
    let index = entry.index;
    let content = gtk::Box::new(gtk::Orientation::Vertical, 2);
    content.add_css_class("okp-up-next-actions-popover");

    let move_up = playlist_menu_action("okp-go-up-symbolic", "Move up", index > 0);
    let move_up_state = Rc::clone(state);
    move_up.connect_clicked(move |_| {
        move_playlist_item(&move_up_state, index, index.saturating_sub(1));
    });
    content.append(&move_up);

    let play_next = playlist_menu_action(
        "okp-media-skip-forward-symbolic",
        "Play next",
        entry.can_play_next,
    );
    let play_next_state = Rc::clone(state);
    play_next.connect_clicked(move |_| {
        play_playlist_item_next(&play_next_state, index);
    });
    content.append(&play_next);

    let move_down = playlist_menu_action("okp-go-down-symbolic", "Move down", can_move_down);
    let move_down_state = Rc::clone(state);
    move_down.connect_clicked(move |_| {
        move_playlist_item(&move_down_state, index, index + 1);
    });
    content.append(&move_down);

    let remove = playlist_menu_action(
        "okp-list-remove-symbolic",
        "Remove from queue",
        entry.state != QueueRowState::Current && has_peers,
    );
    let remove_state = Rc::clone(state);
    remove.connect_clicked(move |_| {
        remove_playlist_item(&remove_state, index);
    });
    content.append(&remove);

    let clear_queue = playlist_menu_action("okp-edit-clear-all-symbolic", "Clear queue", has_peers);
    let clear_queue_state = Rc::clone(state);
    clear_queue.connect_clicked(move |_| {
        clear_playlist_queue(&clear_queue_state);
    });
    content.append(&clear_queue);

    let popover = gtk::Popover::new();
    popover.add_css_class("okp-track-popover");
    crate::controls::sync_popover_theme(&popover);
    let theme_popover = popover.clone();
    popover.connect_map(move |_| crate::controls::sync_popover_theme(&theme_popover));
    popover.set_has_arrow(false);
    popover.set_child(Some(&content));
    popover
}

/// Show the Up Next page of the side panel with the rows for `snapshot`. The view scrolls
/// to the now-playing row when the page opens or the current item changes.
pub(crate) fn render_playlist_panel(controls: &Controls, snapshot: &SidePanelSnapshot) {
    let was_shown =
        controls.side_panel_stack.visible_child_name().as_deref() == Some(SIDE_PANEL_PAGE_UP_NEXT);
    let previous_current = controls.up_next.current_position();
    controls.up_next.set_entries(up_next_entries(snapshot));
    controls
        .side_panel_stack
        .set_visible_child_name(SIDE_PANEL_PAGE_UP_NEXT);
    let current = controls.up_next.current_position();
    if let Some(position) = current
        && (!was_shown || current != previous_current)
    {
        controls.up_next.scroll_to(position);
    }
}

pub(crate) const SIDE_PANEL_PAGE_CHAPTERS: &str = "chapters";
pub(crate) const SIDE_PANEL_PAGE_UP_NEXT: &str = "up-next";
