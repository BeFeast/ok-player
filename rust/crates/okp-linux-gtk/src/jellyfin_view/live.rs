//! New titles of the server come to the pages that are open (#1917). The client reads them and says
//! so; here they are only put where they belong. No page is drawn anew for that, so its place, the
//! filter and the focus stay.

use super::*;
use gtk::gio;
use okp_core::jellyfin::News;

thread_local! {
    /// The libraries of this window thread. The client tells from a thread of its own.
    static OPEN: RefCell<Vec<Weak<LibrarySurface>>> = const { RefCell::new(Vec::new()) };
}

#[derive(Default)]
pub(super) struct Live {
    news: RefCell<News>,
    reconnected: RefCell<Arc<std::sync::atomic::AtomicBool>>,
    /// The number that the pages are right for.
    pub(super) seen: Cell<u64>,
    /// The client was asked what is new. A page that was asked for now could be cut elsewhere than
    /// the rows that are on their way, so it waits.
    pub(super) asked: Cell<bool>,
    page_waits: Cell<bool>,
    /// What changed is put between the rows on screen.
    pub(super) patching: Cell<bool>,
}

fn tell() {
    let open: Vec<_> = OPEN.with_borrow_mut(|open| {
        open.retain(|surface| surface.strong_count() > 0);
        open.iter().filter_map(Weak::upgrade).collect()
    });
    for surface in open {
        surface.news_came();
    }
}

/// Put what the client told about a folder into its rows. False when it does not fit.
fn patch(folder: &mut Folder, news: &Value) -> bool {
    let removed: HashSet<_> = news["removed"].as_array().into_iter().flatten().collect();
    folder.entries.retain(|row| !removed.contains(&row["id"]));
    for new in news["added"].as_array().into_iter().flatten() {
        let at = if new["after"].is_null() {
            0
        } else {
            let mut rows = folder.entries.iter();
            let Some(after) = rows.position(|row| row["id"] == new["after"]) else {
                return false;
            };
            after + 1
        };
        folder.entries.insert(at, new["entry"].clone());
    }
    folder.next = news["nextOffset"].as_u64();
    true
}

/// A folder that is read again behind the rows on screen.
struct Behind {
    root: String,
    id: String,
    entries: Vec<Value>,
    partial: std::collections::BTreeMap<u64, String>,
    /// One of the pages can only be completed from the start of the folder.
    reload_folder: bool,
    /// So many rows were on screen.
    enough: usize,
    hidings: u64,
    opened: u64,
}

impl LibrarySurface {
    /// Hear of the client that is used from now on. Nobody uses it yet, so this does not wait.
    pub(super) fn follow_news(&self) {
        let client = Arc::clone(&self.client.borrow());
        let news = client.lock().unwrap_or_else(|e| e.into_inner()).news();
        news.on_change(|| {
            glib::idle_add_once(tell);
        });
        let reconnected = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.live.reconnected.replace(Arc::clone(&reconnected));
        news.on_reconnect(move || {
            reconnected.store(true, Ordering::Release);
            glib::idle_add_once(tell);
        });
        news.rest(self.state.borrow().private_session);
        self.live.news.replace(news);
        self.live.seen.set(0);
        self.live.asked.set(false);
        self.live.page_waits.set(false);
    }

    /// While the viewer is private the server does not see this player listen.
    pub(crate) fn private_switched(&self, private: bool) {
        self.live.news.borrow().rest(private);
        if !private {
            self.news_came(); // what was told meanwhile
        }
    }

    /// The network and the sleep of the computer end the connection without a word.
    pub(super) fn follow_network(self: &Rc<Self>) {
        OPEN.with_borrow_mut(|open| open.push(Rc::downgrade(self)));
        let me = Rc::downgrade(self);
        gio::NetworkMonitor::default().connect_network_changed(move |_, available| {
            if available && let Some(me) = me.upgrade() {
                me.live.news.borrow().network_changed();
                me.retry_shelves(false);
            }
        });
        let me = Rc::downgrade(self);
        gio::bus_get(
            gio::BusType::System,
            None::<&gio::Cancellable>,
            move |system| {
                // Without that service the connection finds out by itself, only later.
                let Ok(system) = system else { return };
                let subscription = system.subscribe_to_signal(
                    Some("org.freedesktop.login1"),
                    Some("org.freedesktop.login1.Manager"),
                    Some("PrepareForSleep"),
                    Some("/org/freedesktop/login1"),
                    None,
                    gio::DBusSignalFlags::NONE,
                    {
                        let me = me.clone();
                        move |signal| {
                            let sleeps = signal.parameters.child_value(0).get::<bool>();
                            if sleeps == Some(false)
                                && let Some(me) = me.upgrade()
                            {
                                me.live.news.borrow().network_changed();
                                me.retry_shelves(false);
                            }
                        }
                    },
                );
                if let Some(me) = me.upgrade() {
                    me.sleep.replace(Some(subscription));
                }
            },
        );
    }

    /// A page may be read now. If not, it is once the news are here.
    pub(super) fn may_read_page(&self) -> bool {
        let waits = self.live.asked.get();
        self.live.page_waits.set(waits);
        !waits
    }

    pub(super) fn news_came(&self) {
        if self.live.reconnected.borrow().swap(false, Ordering::AcqRel) {
            self.retry_shelves(false);
        }
        let number = self.live.news.borrow().number();
        if self.live.asked.get()
            || number == self.live.seen.get()
            || self.model.borrow().user.is_none()
            || self.state.borrow().private_session
        {
            return;
        }
        let folders: Vec<_> = {
            let model = self.model.borrow();
            let read = model.path.iter().filter_map(|folder| {
                let since = folder.since?;
                Some(json!({"root":folder.root, "parent":folder.id, "since":since}))
            });
            read.collect()
        };
        self.live.asked.set(true);
        let hidings = self.hidings.get();
        let me = self.me.borrow().clone();
        // It can wait behind a slow request, and the viewer can be private by then. The news stay
        // with the client until they are asked for afterwards.
        let wanted = move || {
            let Some(me) = me.upgrade() else { return false };
            let private = me.state.borrow().private_session;
            if private {
                me.live.asked.set(false);
                if me.live.page_waits.take() {
                    glib::idle_add_local_once(move || me.load_more());
                }
            }
            !private
        };
        self.send_while(
            json!({"action":"news","folders":folders}),
            wanted,
            move |me, reply| {
                me.live.asked.set(false);
                me.live.seen.set(reply["news"].as_u64().unwrap_or(number));
                // With other hidden folders all of this is read again.
                if reply["error"].is_null() && me.hidings.get() == hidings {
                    me.take_news(&reply);
                }
                if me.live.page_waits.take() {
                    me.load_more();
                }
                me.news_came();
            },
        );
    }

    fn take_news(&self, reply: &Value) {
        self.live.patching.set(true);
        if reply["home"].is_object() {
            self.take_shelf(self.shelf_turn.get(), reply);
        }
        if reply["closed"].is_array() {
            self.withdraw(reply);
        }
        // Other folders are hidden now, so an open search is asked for again. What it has found goes at
        // once.
        let set = reply["hiddenSet"].as_u64();
        let searches = set.is_some_and(|set| {
            std::mem::replace(&mut self.model.borrow_mut().hidden_set, set) != set
        });
        let list = |name: &str| reply[name].as_array().cloned().unwrap_or_default();
        let mut again = list("reread");
        let number = reply["news"].as_u64();
        let (on_screen, renewed) = {
            let mut model = self.model.borrow_mut();
            let covers = model.covers();
            let mut on_screen = searches && model.drop_found().is_some();
            if let (Some(found), Some(removed)) = (&mut model.found, reply["removed"].as_array()) {
                let before = found.rows.len();
                found.rows.retain(|row| !removed.contains(&row["id"]));
                on_screen |= before != found.rows.len();
            }
            for folder in &mut model.path {
                if folder.since.is_some() {
                    folder.since = number;
                }
            }
            for news in list("folders") {
                let depth = model
                    .path
                    .iter()
                    .position(|folder| news["root"] == folder.root && news["parent"] == folder.id);
                let Some(depth) = depth else { continue };
                // The rows that are read right now can be older than this.
                model.path[depth].stale |= model.path[depth].loading;
                if patch(&mut model.path[depth], &news) {
                    on_screen |= depth + 1 == model.path.len();
                    // A search inside may have found what is gone.
                    let removed = news["removed"].as_array();
                    if let (Some(found), Some(removed)) = (&mut model.found, removed) {
                        found.rows.retain(|row| !removed.contains(&row["id"]));
                    }
                } else {
                    again.push(news);
                }
            }
            let renewed = model.renew_covers(&covers);
            (on_screen, renewed)
        };
        self.shelves_changed(&renewed);
        self.fetch_artwork(renewed);
        if on_screen {
            self.render_grid();
        }
        self.live.patching.set(false);
        for folder in again {
            self.read_behind(&folder);
        }
        if searches || reply["searchChanged"] == true {
            self.search_again();
        }
    }

    /// Something changed in the folder while it was read.
    pub(super) fn read_stale(&self, id: &str) {
        let folder = {
            let mut model = self.model.borrow_mut();
            let mut path = model.path.iter_mut();
            let stale = path.find(|open| open.id == id && open.stale && !open.loading);
            let Some(open) = stale else { return };
            open.stale = false;
            json!({"root":open.root, "parent":open.id})
        };
        self.read_behind(&folder);
    }

    /// A folder could not be read again. The viewer may still have it open later.
    fn read_later(&self, root: String, id: String, opened: u64) {
        let me = self.me.borrow().clone();
        glib::timeout_add_local_once(ASK_AGAIN, move || {
            let Some(me) = me.upgrade() else { return };
            let waits =
                me.model.borrow().path.iter().any(|open| {
                    open.opened == opened && open.since == Some(UNKNOWN) && !open.loading
                });
            if waits {
                me.read_behind(&json!({"root":root, "parent":id}));
            }
        });
    }

    /// Read a folder from its start, and change the rows on screen only when all of them are there.
    pub(super) fn read_behind(&self, folder: &Value) {
        let behind = {
            let mut model = self.model.borrow_mut();
            let mut path = model.path.iter_mut();
            let Some(open) =
                path.find(|open| folder["root"] == open.root && folder["parent"] == open.id)
            else {
                return;
            };
            if open.loading {
                open.stale = true;
                return;
            }
            open.loading = true;
            Behind {
                root: open.root.clone(),
                id: open.id.clone(),
                entries: Vec::new(),
                partial: Default::default(),
                reload_folder: false,
                enough: open.entries.len(),
                hidings: self.hidings.get(),
                opened: open.opened,
            }
        };
        self.read_behind_from(behind, 0);
    }

    fn read_behind_from(&self, mut behind: Behind, offset: u64) {
        let request = json!({"action":"children","root":behind.root,"parent":behind.id,
            "offset":offset});
        self.send(request, move |me, reply| {
            if me.hidings.get() != behind.hidings {
                return;
            }
            if reply["accessDenied"] == true {
                me.withdraw(&reply);
                return;
            }
            // Closed meanwhile, or opened anew: the client goes on where that one is.
            let mut open = me
                .model
                .borrow()
                .path
                .iter()
                .map(|open| open.opened)
                .collect::<Vec<_>>();
            open.retain(|opened| *opened == behind.opened);
            if open.is_empty() {
                return;
            }
            let failed = reply["error"].is_string();
            if !failed {
                let rows = reply["entries"].as_array().into_iter().flatten();
                behind.entries.extend(rows.cloned());
                if let Some(why) = reply["missing"].as_str() {
                    behind.partial.insert(offset, why.to_owned());
                    behind.reload_folder |= reply["reloadFolder"] == true;
                }
                let next = reply["nextOffset"].as_u64().filter(|next| *next > offset);
                if let Some(next) = next.filter(|_| behind.entries.len() < behind.enough) {
                    me.read_behind_from(behind, next);
                    return;
                }
            }
            let (on_screen, renewed) = {
                let mut model = me.model.borrow_mut();
                let depth = model
                    .path
                    .iter()
                    .position(|open| open.opened == behind.opened);
                let Some(depth) = depth else { return };
                let on_screen = depth + 1 == model.path.len();
                let covers = model.covers();
                let open = &mut model.path[depth];
                open.loading = false;
                if failed {
                    // The rows stay, and it is read again soon.
                    (open.since, open.stale) = (Some(UNKNOWN), false);
                    drop(model);
                    me.show_loading();
                    me.read_later(behind.root, behind.id, behind.opened);
                    return;
                }
                open.entries = behind.entries;
                open.partial = behind.partial;
                open.reload_folder = behind.reload_folder;
                open.next = reply["nextOffset"].as_u64().filter(|next| *next > offset);
                open.since = reply["news"].as_u64();
                let renewed = model.renew_covers(&covers);
                (on_screen, renewed)
            };
            me.shelves_changed(&renewed);
            me.fetch_artwork(renewed);
            me.show_loading();
            me.read_stale(&behind.id);
            if on_screen {
                me.live.patching.set(true);
                me.render_grid();
                me.live.patching.set(false);
            }
        });
    }

    /// Take the cards off the page whose rows are gone or are others now.
    pub(super) fn take_out(&self, page: &mut FilteredPage, entries: &[Value]) {
        let now: HashMap<_, _> = entries
            .iter()
            .filter_map(|row| Some((row["id"].as_str()?, row)))
            .collect();
        let mut index = 0;
        page.rows.retain(|row| {
            let stays = row["id"].as_str().and_then(|id| now.get(id)) == Some(&row);
            if stays {
                index += 1;
            } else if let Some(card) = self.grid.child_at_index(index) {
                self.grid.remove(&card);
            }
            stays
        });
    }
}
