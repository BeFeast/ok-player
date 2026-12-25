//! The tab owns its query and navigation. Ranking, merging and triage belong to the core.
use super::*;
use okp_core::youtube_access::{WebCookie, has_youtube_browse_sign_in, parse_netscape_cookie_text};
use okp_core::youtube_browse::{BrowseError, BrowseIdentity, BrowsePage, YoutubeBrowseClient};
use okp_core::youtube_channel::{AccountChannel, is_mark_of, lists_mark, same_sign_in};
use std::io::Read;
use std::sync::PoisonError;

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

/// The session or the account changed. The sign-in is withdrawn first: the writer waits
/// for a file that is being written, and meanwhile nothing may go out with the cookies.
pub(super) fn end_session(channel: &KnownChannel, writer: &CacheWriter) {
    channel.forget();
    writer.invalidate();
}

pub(super) struct Model {
    pub manager: YoutubeManager,
    pub cache: FeedCache,
    /// The saved lists of an account, not shown before it is known who is signed in.
    saved: Option<FeedCache>,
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
        let cache = if private {
            FeedCache::default()
        } else {
            store.load_feed_cache()
        };
        let (cache, saved) = if cache.owner().is_empty() {
            (cache, None)
        } else {
            (FeedCache::default(), Some(cache))
        };
        let mut model = Self {
            prefs: state.view_prefs.clone(),
            manager: YoutubeManager::new(state, private || damaged),
            cache,
            saved,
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
        if let Some(saved) = &mut self.saved {
            saved.forget_progress();
        }
        self.store.clear_watched(now()).is_ok()
    }
    /// Take note of who is signed in now. Lists that another sign-in read go, and the saved
    /// ones of this sign-in come up. The first value says whether something to draw changed,
    /// the second whether lists had to go, also from the disk.
    pub fn identify(&mut self, account: &Account) -> (bool, bool) {
        if self.private {
            return (false, false);
        }
        let mut changed = self.signed != account.signed();
        self.signed = account.signed();
        let ours = |cache: &FeedCache| {
            cache.owner().is_empty() || is_mark_of(cache.owner(), &account.kept)
        };
        let mut dropped = false;
        if !ours(&self.cache) {
            self.take_account_lists();
            (changed, dropped) = (true, true);
        }
        if let Some(mut saved) = self.saved.take() {
            if !ours(&saved) {
                (changed, dropped) = (true, true);
            } else if self.cache.owner().is_empty() {
                // What was read since then without an account is newer.
                saved.feeds.append(&mut self.cache.feeds);
                self.cache = saved;
                changed = true;
            }
        }
        (changed, dropped)
    }
    /// Another sign-in may be there: nothing of the account is shown until
    /// [`Self::identify`] has seen it.
    pub fn hide_account_lists(&mut self) {
        if !self.cache.owner().is_empty() {
            self.saved = Some(self.take_account_lists());
        }
    }
    /// The whole cache as it was. What was read without an account stays in it.
    fn take_account_lists(&mut self) -> FeedCache {
        let whole = std::mem::take(&mut self.cache);
        self.cache.feeds.clone_from(&whole.feeds);
        self.cache.feeds.remove(&FeedKey::Subscriptions.as_key());
        whole
    }
    /// Whose the lists are that this account reads, by the name the cache keeps.
    pub fn owner_for(&self, account: &Account) -> String {
        lists_mark(self.cache.owner(), &account.kept, account.channel.as_ref())
    }
    /// Whether a list just read goes on with those there are. Those of another channel go;
    /// `false` asks for the subscriptions to be read anew, and the rest after them.
    pub fn accepts(&mut self, account: &Account, key: Option<&FeedKey>, first: bool) -> bool {
        let owner = self.owner_for(account);
        let another = self.cache.owner() != owner;
        let dropped = self.cache.claim(&owner);
        !((another && !first) || (dropped && key.is_none()))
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

/// The channel the lists are read as, with the mark of the sign-in it belongs to. It is
/// asked for once in a run of the player and never written down: the cookies file here is
/// not encrypted.
#[derive(Clone, Default)]
pub(super) struct KnownChannel(Arc<Mutex<Known>>);
#[derive(Default)]
struct Known {
    /// Changes when the session or the account does.
    session: u64,
    channel: Option<(String, AccountChannel)>,
}
/// The sign-in as one request may use it: until the session or the account changes.
#[derive(Clone)]
pub(super) struct Permit {
    known: KnownChannel,
    session: u64,
    client: YoutubeBrowseClient,
}
impl KnownChannel {
    fn lock(&self) -> std::sync::MutexGuard<'_, Known> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub fn forget(&self) {
        let mut known = self.lock();
        known.session += 1;
        known.channel = None;
    }
    pub fn permit(&self, client: YoutubeBrowseClient) -> Permit {
        Permit {
            known: self.clone(),
            session: self.lock().session,
            client,
        }
    }
}
impl Permit {
    /// Until it is `false` the cookies may be read and used.
    pub fn holds(&self) -> bool {
        self.known.lock().session == self.session
    }
    fn channel_of(&self, cookies: &[WebCookie]) -> Option<AccountChannel> {
        let known = self.known.lock();
        let (mark, channel) = known.channel.as_ref()?;
        (known.session == self.session && is_mark_of(mark, cookies)).then(|| channel.clone())
    }
    fn keep(&self, cookies: &[WebCookie], channel: &AccountChannel) {
        let mut known = self.known.lock();
        if known.session == self.session {
            known.channel = Some((lists_mark("", cookies, None), channel.clone()));
        }
    }
}

#[derive(Default)]
pub(super) struct Account {
    /// The live sign-in with what YouTube renewed since, or nothing.
    jar: Vec<WebCookie>,
    /// The cookies as the file has them, of an expired sign-in too.
    kept: Vec<WebCookie>,
    channel: Option<AccountChannel>,
}
impl Account {
    pub fn load(path: Option<PathBuf>) -> Self {
        Self::of(
            path.and_then(|p| read_limited(&p, 2 * 1024 * 1024))
                .map(|s| parse_netscape_cookie_text(&s))
                .unwrap_or_default(),
        )
    }
    fn of(kept: Vec<WebCookie>) -> Self {
        let live = has_youtube_browse_sign_in(&kept, now() as u64);
        Self {
            jar: if live { kept.clone() } else { Vec::new() },
            kept,
            channel: None,
        }
    }
    pub fn signed(&self) -> bool {
        !self.jar.is_empty()
    }
    /// Whether the file still has the sign-in that was read from it.
    pub fn still_at(&self, path: Option<PathBuf>) -> bool {
        same_sign_in(&self.kept, &Self::load(path).kept)
    }
    fn identity(&self, key: Option<&FeedKey>, private: bool) -> BrowseIdentity<'_> {
        if private {
            BrowseIdentity::PrivateSession
        } else if self.signed() && matches!(key, None | Some(FeedKey::Subscriptions)) {
            BrowseIdentity::Account(&self.jar)
        } else {
            // Only the account's own lists are read as the account: YouTube could record
            // the rest in its history.
            BrowseIdentity::SignedOut
        }
    }
    fn renew(&mut self, rotated: &[WebCookie]) {
        // Rotations belong only to this in-memory browse session.
        okp_core::youtube_signing::apply_cookie_updates(&mut self.jar, rotated, now() as u64);
    }
    /// `ask` lets YouTube be asked which channel is active when nobody knows yet.
    pub fn fetch(
        &mut self,
        permit: &Permit,
        ask: bool,
        key: Option<&FeedKey>,
        name: &str,
        token: Option<&str>,
        private: bool,
    ) -> Result<BrowsePage, BrowseError> {
        let client = permit.client.clone();
        if matches!(self.identity(key, private), BrowseIdentity::Account(_)) {
            if self.channel.is_none() {
                self.channel = permit.channel_of(&self.kept);
            }
            if self.channel.is_none() && ask && permit.holds() {
                let rotated = Arc::new(Mutex::new(Vec::new()));
                self.channel = client
                    .clone()
                    .collecting_rotated(rotated.clone())
                    .fetch_active_channel(self.identity(key, private))
                    .ok();
                let rotated =
                    std::mem::take(&mut *rotated.lock().unwrap_or_else(PoisonError::into_inner));
                self.renew(&rotated);
                if let Some(channel) = &self.channel {
                    permit.keep(&self.kept, channel);
                }
            }
            // The session may have become private while this waited.
            if !permit.holds() {
                return Err(BrowseError::PrivateSession);
            }
        }
        let client = client.with_channel(self.channel.as_ref());
        let identity = self.identity(key, private);
        let page = match key {
            None => client.fetch_channels(identity, token),
            Some(FeedKey::Subscriptions) => client.fetch_subscriptions(identity, token),
            Some(FeedKey::Search(q)) => client.search_youtube(identity, q, token),
            Some(FeedKey::Channel(id)) => {
                client.fetch_channel_videos(identity, id, token, Some(name))
            }
        }?;
        if page.signed {
            self.renew(&page.rotated_cookies);
        }
        Ok(page)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use okp_core::youtube_channel::UNKNOWN_CHANNEL;
    #[test]
    fn only_the_accounts_own_lists_use_its_cookies() {
        let account = signed_in("one");
        assert!(matches!(
            account.identity(Some(&FeedKey::Subscriptions), false),
            BrowseIdentity::Account(_)
        ));
        assert!(matches!(
            account.identity(Some(&FeedKey::Search("jazz".into())), false),
            BrowseIdentity::SignedOut
        ));
        assert!(matches!(
            account.identity(Some(&FeedKey::Channel("UC1".into())), false),
            BrowseIdentity::SignedOut
        ));
        assert!(matches!(
            account.identity(None, true),
            BrowseIdentity::PrivateSession
        ));
    }

    fn signed_in(login: &str) -> Account {
        let line = |name: &str, value: &str| {
            format!(".youtube.com\tTRUE\t/\tTRUE\t4102444800\t{name}\t{value}\n")
        };
        let account = Account::of(parse_netscape_cookie_text(
            &(line("SAPISID", "fixture") + &line("LOGIN_INFO", login)),
        ));
        assert!(account.signed());
        account
    }

    fn subscriptions(id: &str) -> BrowsePage {
        BrowsePage {
            videos: vec![FeedVideo {
                video_id: id.into(),
                ..video()
            }],
            signed: true,
            ..BrowsePage::default()
        }
    }

    #[test]
    fn saved_lists_come_up_for_their_own_sign_in_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = YoutubeManagerStore::new(dir.path());
        let mut m = Model::open(store.clone(), false);
        let one = signed_in("one");
        let owner = m.owner_for(&one);
        m.cache.claim(&owner);
        assert!(m.page(
            Some(&FeedKey::Subscriptions),
            &subscriptions("vidOne00001"),
            true
        ));
        assert!(
            m.cache.account_note().is_some(),
            "nobody asked for the channel"
        );
        store.save_feed_cache(&m.cache, false).unwrap();
        let listed = |m: &Model| m.cache.find_video("vidOne00001").is_some();

        // Nothing is shown before it is known who is signed in.
        let mut again = Model::open(store.clone(), false);
        assert!(!listed(&again));
        let search = FeedKey::search("jazz");
        again.page(Some(&search), &subscriptions("vidSearch01"), true);
        assert_eq!(again.identify(&signed_in("one")), (true, false));
        assert!(listed(&again) && again.cache.feed(&search).is_some());
        assert_eq!(again.identify(&signed_in("one")), (false, false));
        assert_eq!(again.owner_for(&signed_in("one")), owner);

        // Another channel of the same account, somebody else, and nobody.
        for other in [signed_in("two"), Account::default()] {
            let mut fresh = Model::open(store.clone(), false);
            assert!(fresh.identify(&other).1);
            assert!(!listed(&fresh));
            let mut shown = Model::open(store.clone(), false);
            shown.identify(&signed_in("one"));
            assert_eq!(shown.identify(&other), (true, true));
            assert!(!listed(&shown));
        }
        // A private session leaves the saved lists alone.
        let mut private = Model::open(store.clone(), true);
        assert_eq!(private.identify(&Account::default()), (false, false));
    }

    #[test]
    fn lists_of_a_channel_that_became_known_replace_the_personal_ones() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = Model::open(YoutubeManagerStore::new(dir.path()), false);
        let mut account = signed_in("one");
        let unknown = m.owner_for(&account);
        m.cache.claim(&unknown);
        m.page(
            Some(&FeedKey::Subscriptions),
            &subscriptions("vidOne00001"),
            true,
        );
        account.channel = AccountChannel::parse("1.0.100000000000000000001.lists");
        let known = m.owner_for(&account);
        assert!(unknown.ends_with(UNKNOWN_CHANNEL) && !known.ends_with(UNKNOWN_CHANNEL));
        assert!(m.cache.claim(&known));
        assert!(m.cache.find_video("vidOne00001").is_none());

        let memory = KnownChannel::default();
        let permit = memory.permit(YoutubeBrowseClient::default());
        permit.keep(&account.kept, account.channel.as_ref().unwrap());
        assert_eq!(permit.channel_of(&signed_in("one").kept), account.channel);
        assert_eq!(permit.channel_of(&signed_in("two").kept), None);
        memory.forget();
        permit.keep(&account.kept, account.channel.as_ref().unwrap());
        let next = memory.permit(YoutubeBrowseClient::default());
        assert_eq!(next.channel_of(&account.kept), None);
    }

    #[test]
    fn hidden_lists_come_back_for_the_same_sign_in_only() {
        for (login, stays) in [("one", true), ("two", false)] {
            let dir = tempfile::tempdir().unwrap();
            let mut m = Model::open(YoutubeManagerStore::new(dir.path()), false);
            let owner = m.owner_for(&signed_in("one"));
            m.cache.claim(&owner);
            m.page(
                Some(&FeedKey::Subscriptions),
                &subscriptions("vidOne00001"),
                true,
            );
            let search = FeedKey::search("jazz");
            m.page(Some(&search), &subscriptions("vidSearch01"), true);
            m.hide_account_lists();
            m.hide_account_lists();
            assert!(m.cache.feed(&search).is_some());
            assert!(m.cache.find_video("vidOne00001").is_none());
            assert_eq!(m.identify(&signed_in(login)), (true, !stays));
            assert!(m.cache.feed(&search).is_some());
            assert_eq!(m.cache.find_video("vidOne00001").is_some(), stays);
        }
    }

    #[test]
    fn the_sign_in_is_withdrawn_before_the_writer_is_waited_for() {
        let (channel, writer) = (KnownChannel::default(), Arc::new(CacheWriter::default()));
        let permit = channel.permit(YoutubeBrowseClient::default());
        let writing = writer.serial.lock().unwrap();
        let ending = std::thread::spawn({
            let writer = writer.clone();
            move || end_session(&channel, &writer)
        });
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while permit.holds() && std::time::Instant::now() < limit {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!permit.holds());
        assert!(!ending.is_finished());
        drop(writing);
        ending.join().unwrap();
    }

    /// Answers one request after the other and reports the head of each.
    pub(in crate::youtube_view) fn site(
        replies: Vec<(String, Box<dyn FnOnce() + Send>)>,
    ) -> (YoutubeBrowseClient, std::thread::JoinHandle<Vec<String>>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let served = std::thread::spawn(move || {
            let mut heads = Vec::new();
            for (body, before) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut text = Vec::new();
                let mut chunk = [0; 4096];
                // The bodies sent here are short and come with the head or right after it.
                while !text.windows(4).any(|end| end == b"\r\n\r\n") {
                    let n = stream.read(&mut chunk).unwrap();
                    text.extend_from_slice(&chunk[..n]);
                }
                heads.push(String::from_utf8_lossy(&text).to_lowercase());
                before();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                let _ = stream.shutdown(std::net::Shutdown::Write);
                let _ = stream.read_to_end(&mut Vec::new());
            }
            // Whoever comes now was not expected.
            listener.set_nonblocking(true).unwrap();
            if listener.accept().is_ok() {
                heads.push("one more".into());
            }
            heads
        });
        (
            YoutubeBrowseClient::for_loopback_test(origin, now() as u64),
            served,
        )
    }

    pub(in crate::youtube_view) const WEB_PAGE: &str = "<script>ytcfg.set({\"LOGGED_IN\":true,\"DELEGATED_SESSION_ID\":\"100000000000000000001\"});</script>";

    fn read(account: &mut Account, permit: &Permit) -> Result<BrowsePage, BrowseError> {
        account.fetch(permit, true, Some(&FeedKey::Subscriptions), "", None, false)
    }

    #[test]
    fn the_lists_are_read_as_the_channel_and_it_is_asked_for_once() {
        let none = || Box::new(|| ()) as Box<dyn FnOnce() + Send>;
        let (client, served) = site(vec![
            (WEB_PAGE.into(), none()),
            ("{}".into(), none()),
            ("{}".into(), none()),
        ]);
        let memory = KnownChannel::default();
        for _ in 0..2 {
            read(&mut signed_in("one"), &memory.permit(client.clone())).unwrap();
        }
        let heads = served.join().unwrap();
        assert_eq!(heads.len(), 3);
        assert!(heads[0].starts_with("get / ") && !heads[0].contains("x-goog-pageid"));
        for list in &heads[1..] {
            assert!(list.contains("\r\nx-goog-pageid: 100000000000000000001\r\n"));
        }
    }

    #[test]
    fn a_session_that_ends_while_the_channel_is_asked_for_sends_nothing_more() {
        let memory = KnownChannel::default();
        let ends = memory.clone();
        let (client, served) = site(vec![(
            WEB_PAGE.into(),
            Box::new(move || ends.forget()) as Box<dyn FnOnce() + Send>,
        )]);
        let mut account = signed_in("one");
        let permit = memory.permit(client.clone());
        assert_eq!(
            read(&mut account, &permit),
            Err(BrowseError::PrivateSession)
        );
        assert_eq!(served.join().unwrap().len(), 1);
        assert_eq!(memory.permit(client).channel_of(&account.kept), None);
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
