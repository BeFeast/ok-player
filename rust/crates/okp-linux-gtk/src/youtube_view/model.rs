//! The tab owns its query and navigation. Ranking, merging and triage belong to the core.
use super::*;
use okp_core::youtube_access::{WebCookie, has_youtube_browse_sign_in, parse_netscape_cookie_text};
use okp_core::youtube_browse::{BrowseError, BrowseIdentity, BrowsePage, YoutubeBrowseClient};
use std::io::Read;

pub(super) fn now() -> i64 {
    glib::real_time() / 1_000_000
}
pub(super) fn context() -> RankContext {
    RankContext {
        now_unix: now(),
        local_hour: glib::DateTime::now_local().map_or(12, |d| d.hour() as u8),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Next,
    Previous,
    Play,
    Queue,
    Later,
    Viewed,
    Star,
    More,
    Less,
    Hide,
    Undo,
    Rail,
    Search,
}
impl Action {
    /// The action of a key press. The US key in the same place comes first, because a
    /// Russian or Hebrew layout types `.` or `/` on the key of another action.
    pub(super) fn pressed(key: gdk::Key, us_key: Option<&str>) -> Option<Self> {
        us_key
            .and_then(gdk::Key::from_name)
            .and_then(Self::key)
            .or_else(|| Self::key(key))
    }

    pub(super) fn key(key: gdk::Key) -> Option<Self> {
        use Action::*;
        Some(match key {
            gdk::Key::Return | gdk::Key::KP_Enter => Play,
            gdk::Key::KP_Add => More,
            gdk::Key::KP_Subtract => Less,
            _ => match key.to_unicode()?.to_ascii_lowercase() {
                'j' => Next,
                'k' => Previous,
                'q' => Queue,
                'l' => Later,
                'm' => Viewed,
                's' => Star,
                '+' => More,
                '-' => Less,
                'h' => Hide,
                'z' => Undo,
                '[' => Rail,
                '/' => Search,
                _ => return None,
            },
        })
    }

    pub(super) fn triage(self, v: &FeedVideo, s: &YoutubeUserState) -> Option<TriageAction> {
        use Action::*;
        Some(match self {
            Later => TriageAction::WatchLater {
                video: v.clone(),
                present: !s.is_watch_later(&v.video_id),
                index: None,
            },
            Star => TriageAction::Favorite {
                video: v.clone(),
                starred: !s.is_favorite(&v.video_id),
            },
            Viewed => TriageAction::MarkViewed {
                video_id: v.video_id.clone(),
                state: if watch_status(v, s) == WatchStatus::Viewed {
                    ViewedOverride::Unviewed
                } else {
                    ViewedOverride::Viewed
                },
            },
            More | Less => TriageAction::taste_for_video(
                v,
                if self == More {
                    TastePolarity::More
                } else {
                    TastePolarity::Less
                },
            ),
            Hide => TriageAction::HideVideo {
                video_id: v.video_id.clone(),
                hidden: true,
            },
            _ => return None,
        })
    }
}

/// Only one snapshot may reach the state directory at a time. Entering private
/// mode drains a write already in progress and invalidates all queued snapshots.
#[derive(Default)]
pub(super) struct CacheWriter {
    serial: Mutex<u64>,
    next: std::sync::atomic::AtomicU64,
}
impl CacheWriter {
    pub fn ticket(&self) -> u64 {
        self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }
    pub fn invalidate(&self) {
        if let Ok(mut serial) = self.serial.lock() {
            *serial = self.ticket();
        }
    }
    pub fn write(&self, ticket: u64, store: &YoutubeManagerStore, cache: &FeedCache) -> bool {
        let Ok(mut serial) = self.serial.lock() else {
            return false;
        };
        if ticket <= *serial {
            return true;
        }
        *serial = ticket;
        store.save_feed_cache(cache, false).is_ok()
    }
}

pub(super) struct Model {
    pub manager: YoutubeManager,
    pub cache: FeedCache,
    pub prefs: ViewPrefs,
    pub feed: FeedKind,
    pub signed: bool,
    pub private: bool,
    pub damaged: bool,
    pub(super) store: YoutubeManagerStore,
}

impl Model {
    pub fn open(store: YoutubeManagerStore, private: bool) -> Self {
        let loaded = store.load_user_state();
        let damaged = loaded.is_err();
        let state = loaded.unwrap_or_default();
        let mut model = Self {
            prefs: state.view_prefs.clone(),
            manager: YoutubeManager::new(state, private || damaged),
            cache: if private {
                FeedCache::default()
            } else {
                store.load_feed_cache()
            },
            feed: FeedKind::ForMe,
            private,
            damaged,
            signed: false,
            store,
        };
        if model.writable()
            && model.store.holds_account_progress()
            && model.manager.edit(|_| {}).is_ok()
        {
            model.save();
        }
        model
    }
    pub fn change_session(&mut self, private: bool) {
        *self = Self::open(self.store.clone(), private);
    }
    pub fn writable(&self) -> bool {
        !self.private && !self.damaged
    }
    pub fn save(&mut self) -> bool {
        if !self.writable() || !self.manager.is_dirty() {
            return false;
        }
        if self
            .store
            .save_user_state(self.manager.state(), self.private)
            .is_err()
        {
            return false;
        }
        self.manager.mark_saved();
        true
    }
    /// The watch history was cleared. `false` when the files could not be changed.
    pub fn clear_watched(&mut self) -> bool {
        self.manager.clear_watched(now());
        self.cache.forget_progress();
        self.store.clear_watched(now()).is_ok()
    }
    pub fn page(&mut self, key: Option<&FeedKey>, page: &BrowsePage, first: bool) -> bool {
        if self.private && (page.signed || matches!(key, None | Some(FeedKey::Subscriptions))) {
            return false;
        }
        if let Some(key) = key {
            self.cache.store_page(key, page, first, now());
        } else {
            self.cache.store_channels(page, first, now());
        }
        true
    }
    pub fn query(&self, feed: FeedKind, text: Option<String>) -> FeedResult {
        let mut q = FeedQuery::new(feed, &self.prefs);
        q.text_filter = text;
        run_query(
            &q,
            &self.cache,
            self.manager.state(),
            context(),
            RankerHooks::default(),
        )
    }
    pub fn key(&self) -> Option<FeedKey> {
        match &self.feed {
            FeedKind::Channel(id) => Some(FeedKey::Channel(id.clone())),
            FeedKind::Search(q) => Some(FeedKey::search(q)),
            FeedKind::AllSubscriptions | FeedKind::ForMe | FeedKind::Group(_) if self.signed => {
                Some(FeedKey::Subscriptions)
            }
            _ => None,
        }
    }
    pub fn channel_name(&self, id: &str) -> String {
        self.cache
            .channels
            .iter()
            .find(|c| c.channel_id == id)
            .map(|c| c.name.clone())
            .or_else(|| self.manager.state().channel(id).map(|c| c.name.clone()))
            .or_else(|| {
                self.cache.entries().find_map(|(_, v)| {
                    if v.channel_id.as_deref() == Some(id) {
                        v.channel_name.clone()
                    } else {
                        None
                    }
                })
            })
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "Channel".into())
    }
    pub fn title(&self) -> String {
        match &self.feed {
            FeedKind::Channel(id) => self.channel_name(id),
            FeedKind::Search(q) => format!("Search · {q}"),
            FeedKind::Group(id) => self
                .manager
                .state()
                .group(id)
                .map_or_else(|| "Group".into(), |g| g.name.clone()),
            FeedKind::ForMe => "For Me".into(),
            FeedKind::AllSubscriptions => "Subscriptions".into(),
            FeedKind::WatchLater => "Watch Later".into(),
            FeedKind::Favorites => "Favorites".into(),
        }
    }
}

pub(super) fn read_limited(path: &std::path::Path, max: u64) -> Option<String> {
    let f = std::fs::File::open(path).ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut s = String::new();
    f.take(max + 1).read_to_string(&mut s).ok()?;
    (s.len() as u64 <= max).then_some(s)
}

#[derive(Default)]
pub(super) struct Account(Vec<WebCookie>);
impl Account {
    pub fn load(path: Option<PathBuf>) -> Self {
        let jar = path
            .and_then(|p| read_limited(&p, 2 * 1024 * 1024))
            .map(|s| parse_netscape_cookie_text(&s))
            .unwrap_or_default();
        if has_youtube_browse_sign_in(&jar, now() as u64) {
            Self(jar)
        } else {
            Self::default()
        }
    }
    pub fn signed(&self) -> bool {
        !self.0.is_empty()
    }
    fn identity(&self, key: Option<&FeedKey>, private: bool) -> BrowseIdentity<'_> {
        // Authenticated searches can be recorded in account history.
        if matches!(key, Some(FeedKey::Search(_))) {
            BrowseIdentity::SignedOut
        } else if private {
            BrowseIdentity::PrivateSession
        } else if self.signed() {
            BrowseIdentity::Account(&self.0)
        } else {
            BrowseIdentity::SignedOut
        }
    }
    pub fn fetch(
        &mut self,
        key: Option<&FeedKey>,
        name: &str,
        token: Option<&str>,
        private: bool,
    ) -> Result<BrowsePage, BrowseError> {
        let identity = self.identity(key, private);
        let client = YoutubeBrowseClient::default();
        let page = match key {
            None => client.fetch_channels(identity, token),
            Some(FeedKey::Subscriptions) => client.fetch_subscriptions(identity, token),
            Some(FeedKey::Search(q)) => client.search_youtube(identity, q, token),
            Some(FeedKey::Channel(id)) => {
                client.fetch_channel_videos(identity, id, token, Some(name))
            }
        }?;
        // Rotations belong only to this in-memory browse session.
        if page.signed {
            okp_core::youtube_signing::apply_cookie_updates(
                &mut self.0,
                &page.rotated_cookies,
                now() as u64,
            );
        }
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn youtube_search_ignores_account_cookies() {
        let account = Account(parse_netscape_cookie_text(
            ".youtube.com\tTRUE\t/\tTRUE\t4102444800\tSAPISID\tfixture\n",
        ));
        assert!(matches!(
            account.identity(Some(&FeedKey::Subscriptions), false),
            BrowseIdentity::Account(_)
        ));
        assert!(matches!(
            account.identity(Some(&FeedKey::Search("jazz".into())), false),
            BrowseIdentity::SignedOut
        ));
    }
    fn video() -> FeedVideo {
        FeedVideo {
            video_id: "Abc123Def45".into(),
            channel_id: Some(format!("UC{}", "A".repeat(22))),
            title: "One example".into(),
            ..FeedVideo::default()
        }
    }
    #[test]
    fn triage_keys_work_in_a_layout_without_latin_letters() {
        for (key, us_key, action) in [
            (gdk::Key::j, None, Action::Next),
            (gdk::Key::slash, None, Action::Search),
            // Russian: J, [ and / type letters or another key's symbol.
            (gdk::Key::Cyrillic_o, Some("j"), Action::Next),
            (gdk::Key::Cyrillic_ha, Some("bracketleft"), Action::Rail),
            (gdk::Key::period, Some("slash"), Action::Search),
            // Hebrew: Q types a slash.
            (gdk::Key::slash, Some("q"), Action::Queue),
            // Shift+= types a plus in both.
            (gdk::Key::plus, Some("equal"), Action::More),
        ] {
            assert_eq!(
                Action::pressed(key, us_key),
                Some(action),
                "{key:?} on {us_key:?}"
            );
        }
        assert_eq!(Action::pressed(gdk::Key::Cyrillic_a, Some("f")), None);
    }

    #[test]
    fn private_switch_discards_signed_replies_and_never_persists_public_search_or_edits() {
        let dir = tempfile::tempdir().unwrap();
        let store = YoutubeManagerStore::new(dir.path());
        let mut m = Model::open(store.clone(), false);
        let mut page = BrowsePage {
            videos: vec![video()],
            signed: true,
            ..BrowsePage::default()
        };
        m.change_session(true);
        assert!(!m.page(Some(&FeedKey::Subscriptions), &page, true));
        assert!(m.cache.feeds.is_empty());
        page.signed = false;
        assert!(m.page(Some(&FeedKey::search("rust")), &page, true));
        assert_eq!(
            m.query(FeedKind::Search("rust".into()), None).items.len(),
            1
        );
        assert!(
            m.manager
                .apply(
                    Action::Star.triage(&video(), m.manager.state()).unwrap(),
                    now()
                )
                .is_err()
        );
        assert!(
            !m.manager
                .record_playback(&video().video_id, None, 20., 30., true, now())
        );
        assert!(!m.save());
        let writer = CacheWriter::default();
        let pending = writer.ticket();
        writer.invalidate();
        assert!(writer.write(pending, &store, &m.cache));
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        m.change_session(false);
        assert!(m.cache.feeds.is_empty());
    }
    #[test]
    fn clearing_the_history_forgets_what_was_watched() {
        let dir = tempfile::tempdir().unwrap();
        let store = YoutubeManagerStore::new(dir.path());
        let mut m = Model::open(store.clone(), false);
        assert!(
            m.manager
                .record_playback(&video().video_id, None, 20., 30., true, now())
        );
        assert!(m.save());
        assert!(m.clear_watched());
        assert!(m.manager.state().watch_metrics.is_empty());
        assert!(store.load_user_state().unwrap().watch_metrics.is_empty());
    }
    #[test]
    fn keyboard_triage_hides_exact_video_and_undo_recovers_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = YoutubeManagerStore::new(dir.path());
        let mut m = Model::open(store.clone(), false);
        let other = FeedVideo {
            video_id: "Xbc123Def45".into(),
            ..video()
        };
        m.page(
            Some(&FeedKey::Subscriptions),
            &BrowsePage {
                videos: vec![video(), other],
                ..BrowsePage::default()
            },
            true,
        );
        for key in [
            gdk::Key::l,
            gdk::Key::s,
            gdk::Key::plus,
            gdk::Key::minus,
            gdk::Key::m,
            gdk::Key::h,
        ] {
            let a = Action::key(key)
                .unwrap()
                .triage(&video(), m.manager.state())
                .unwrap();
            assert_eq!(m.manager.apply(a, now()), Ok(true));
        }
        assert!(m.manager.state().is_watch_later(&video().video_id));
        assert!(m.manager.state().is_favorite(&video().video_id));
        assert!(m.save());
        let mut imported = YoutubeUserState::default();
        import_state_json(
            &mut imported,
            &export_state_json(m.manager.state()),
            ImportMode::Merge,
        )
        .unwrap();
        assert!(imported.hidden_videos[&video().video_id].hidden);
        m.prefs.status_filter = StatusFilter::All;
        assert_eq!(m.query(FeedKind::ForMe, None).items.len(), 1);
        assert_eq!(Action::key(gdk::Key::z), Some(Action::Undo));
        m.manager.undo(now()).unwrap();
        assert_eq!(m.query(FeedKind::ForMe, None).items.len(), 2);
        m.manager
            .apply(
                TriageAction::MuteChannel {
                    channel_id: video().channel_id.unwrap(),
                    name: "Channel".into(),
                    muted: true,
                },
                now(),
            )
            .unwrap();
        assert!(m.query(FeedKind::ForMe, None).items.is_empty());
        m.manager.undo(now()).unwrap();
        assert_eq!(m.query(FeedKind::ForMe, None).items.len(), 2);
    }
    #[test]
    fn view_mode_round_trips_and_scroll_memory_clamps_only_when_feed_shrinks() {
        let dir = tempfile::tempdir().unwrap();
        let store = YoutubeManagerStore::new(dir.path());
        let mut m = Model::open(store.clone(), false);
        assert_eq!(m.prefs.view_mode, ViewMode::List);
        m.prefs.view_mode = ViewMode::Grid;
        m.manager
            .edit(|s| s.set_view_prefs(m.prefs.clone(), now()))
            .unwrap();
        assert!(m.save());
        assert_eq!(Model::open(store, false).prefs.view_mode, ViewMode::Grid);
        let mut cursor = Cursor {
            index: 3,
            scroll: 413.25,
        };
        cursor.step(1, 4);
        assert_eq!(cursor.index, 3);
        cursor.step(-1, 4);
        assert_eq!(cursor.index, 2);
        assert_eq!(cursor.restore(1200., 700.), 413.25);
        assert_eq!(cursor.restore(800., 700.), 100.);
        assert_eq!(cursor.restore(500., 700.), 0.);
    }
}
