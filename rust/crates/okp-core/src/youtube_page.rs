//! The YouTube page of a shell that talks JSON: one request in, one reply out.
//!
//! The page keeps the user's lists, the feed cache and the private-session rule,
//! so a shell only draws what [`YoutubePage::request`] returns. Requests may come
//! from several threads. `fetch` is the only one that uses the network, and it
//! does not hold the page while it waits for YouTube.
//!
//! The shell owns the account: it passes the cookies of its own sign-in with a
//! `fetch`. They are used for that request only, never stored here, and never
//! read in a private session or for anything but the account's own lists.
//!
//! Which channel of the account those lists are of, YouTube's web page is asked
//! once after a sign-in ([`crate::youtube_channel`]). The reply to a `fetch` has
//! the answer as `channel`; the shell keeps it with the cookies, exactly as long
//! as them, and passes it with the next `fetch`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::youtube_access::{WebCookie, has_youtube_browse_sign_in, youtube_video_id};
use crate::youtube_browse::{
    BrowseError, BrowseIdentity, BrowsePage, FeedVideo, YoutubeBrowseClient, is_channel_id,
};
use crate::youtube_channel::{AccountChannel, UNKNOWN_CHANNEL};
use crate::youtube_manager::{
    FeedCache, FeedKey, TastePolarity, TasteTarget, TriageAction, ViewPrefs, ViewedOverride,
    YoutubeManager, YoutubeManagerStore, normalize_keyword,
};
use crate::youtube_ranker::{
    FeedKind, FeedQuery, FeedResult, RankContext, RankedVideo, RankerHooks, StatusFilter,
    WatchStatus, run_query, watch_status,
};
use crate::youtube_signing::apply_cookie_updates;

/// Pages of the subscribed-channels list read in one refresh.
const MAX_CHANNEL_PAGES: usize = 20;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    /// Enter or leave a private session. `session` is the shell's new number.
    Session {
        private: bool,
        session: u64,
    },
    /// The account was signed out or replaced: drop everything it showed.
    Forget {
        session: u64,
    },
    /// Before the first `view`, from a shell that cannot tell by itself whose the
    /// saved lists are: they stay only when they are of the `channel` kept with the
    /// sign-in there is now. A removal that failed is made up for here.
    Account {
        #[serde(default)]
        channel: Option<String>,
        session: u64,
    },
    /// Everything the page draws.
    View {
        feed: String,
        #[serde(default)]
        text: String,
        hour: u8,
        limit: usize,
    },
    /// Read one page from YouTube. `feed` is `subscriptions`, `channels`,
    /// `channel:<id>` or `search:<query>`.
    Fetch {
        feed: String,
        #[serde(default)]
        more: bool,
        #[serde(default)]
        cookies: Vec<WebCookie>,
        /// The channel kept with these cookies, as an earlier reply gave it.
        #[serde(default)]
        channel: Option<String>,
        /// The session the shell asked in. A request from an earlier one is dropped.
        session: u64,
    },
    Prefs {
        prefs: ViewPrefs,
    },
    Triage {
        action: CardAction,
        video_id: String,
    },
    Channel {
        action: ChannelAction,
        channel_id: String,
        #[serde(default)]
        group_id: Option<String>,
    },
    HideKeyword {
        keyword: String,
    },
    /// Save a search as a topic, or remove the saved one.
    Topic {
        query: String,
    },
    Undo,
    /// The watch history was cleared: forget how far each video got and what was
    /// marked viewed, on the disk too and also in a private session.
    ClearWatched,
    Progress {
        url: String,
        position: f64,
        duration: f64,
        finished: bool,
    },
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CardAction {
    Later,
    Star,
    Viewed,
    More,
    Less,
    Hide,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ChannelAction {
    Pin,
    Mute,
    /// Put the channel into `group_id`, or take it out.
    Group,
}

struct Model {
    manager: YoutubeManager,
    cache: FeedCache,
    prefs: ViewPrefs,
    private: bool,
    damaged: bool,
    /// The shell's session number: it changes with the private session and the
    /// account, and a request or reply of another session is dropped.
    epoch: u64,
    /// The channel this session reads the account's lists as, once it is known.
    channel: Option<AccountChannel>,
    /// The lists of the account come from the disk, not from this session.
    from_disk: bool,
    /// The state file as this page last read or wrote it.
    revision: Revision,
}

type Revision = Option<(SystemTime, u64)>;

fn revision(store: &YoutubeManagerStore) -> Revision {
    let file = std::fs::metadata(store.user_state_path()).ok()?;
    Some((file.modified().ok()?, file.len()))
}

pub struct YoutubePage {
    store: YoutubeManagerStore,
    client: YoutubeBrowseClient,
    model: Mutex<Model>,
    /// What a test does between the answer about the channel and the first list.
    #[cfg(test)]
    channel_known: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() as i64)
}

fn parse_feed(id: &str) -> Option<FeedKind> {
    Some(match id {
        "for_me" => FeedKind::ForMe,
        "subscriptions" => FeedKind::AllSubscriptions,
        "watch_later" => FeedKind::WatchLater,
        "favorites" => FeedKind::Favorites,
        _ => match id.split_once(':')? {
            ("group", id) if !id.is_empty() => FeedKind::Group(id.to_owned()),
            ("channel", id) if is_channel_id(id) => FeedKind::Channel(id.to_owned()),
            ("search", query) if !query.trim().is_empty() => {
                FeedKind::Search(query.trim().to_owned())
            }
            _ => return None,
        },
    })
}

/// The fetched list behind a feed. The user's own lists have none.
fn source_of(feed: &FeedKind) -> Option<FeedKey> {
    match feed {
        FeedKind::Channel(id) => Some(FeedKey::Channel(id.clone())),
        FeedKind::Search(query) => Some(FeedKey::search(query)),
        FeedKind::ForMe | FeedKind::AllSubscriptions | FeedKind::Group(_) => {
            Some(FeedKey::Subscriptions)
        }
        FeedKind::WatchLater | FeedKind::Favorites => None,
    }
}

impl Model {
    fn open(store: &YoutubeManagerStore, private: bool, epoch: u64) -> Self {
        let revision = revision(store);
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
            private,
            damaged,
            epoch,
            channel: None,
            from_disk: true,
            revision,
        };
        if model.writable() && store.holds_account_progress() && model.manager.edit(|_| {}).is_ok()
        {
            model.save(store);
        }
        model
    }

    fn writable(&self) -> bool {
        !self.private && !self.damaged
    }

    /// Another copy of the player or a restored backup changed the file: take its
    /// records over, and never replace one this version cannot read. `false` when
    /// it cannot be read.
    fn catch_up(&mut self, store: &YoutubeManagerStore) -> bool {
        let on_disk = revision(store);
        if !self.writable() || on_disk == self.revision {
            return true;
        }
        let merged = store.load_user_state().is_ok_and(|disk| {
            if disk.watched_cleared_at_unix > self.manager.state().watched_cleared_at_unix {
                self.cache.forget_progress();
            }
            self.manager
                .edit(|state| {
                    state.merge_from(disk);
                })
                .is_ok()
        });
        if merged {
            self.revision = on_disk;
        } else {
            self.damaged = true;
            self.manager.set_private_session(true);
        }
        merged
    }

    /// `false` only when a change could not be written.
    fn save(&mut self, store: &YoutubeManagerStore) -> bool {
        if !self.writable() || !self.manager.is_dirty() {
            return true;
        }
        if !self.catch_up(store) {
            return false;
        }
        let saved = store.save_user_state(self.manager.state(), false).is_ok();
        if saved {
            self.manager.mark_saved();
            self.revision = revision(store);
        }
        saved
    }

    fn channel_name(&self, id: &str) -> String {
        self.cache
            .channels
            .iter()
            .find(|c| c.channel_id == id)
            .map(|c| c.name.clone())
            .or_else(|| self.manager.state().channel(id).map(|c| c.name.clone()))
            .filter(|name| !name.is_empty())
            .or_else(|| {
                self.cache.entries().find_map(|(_, v)| {
                    (v.channel_id.as_deref() == Some(id))
                        .then(|| v.channel_name.clone())
                        .flatten()
                })
            })
            .unwrap_or_else(|| "Channel".into())
    }

    fn title(&self, feed: &FeedKind) -> String {
        match feed {
            FeedKind::Channel(id) => self.channel_name(id),
            FeedKind::Search(query) => query.clone(),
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

    fn run(&self, query: &FeedQuery, context: RankContext) -> FeedResult {
        run_query(
            query,
            &self.cache,
            self.manager.state(),
            context,
            RankerHooks::default(),
        )
    }

    fn video(&self, id: &str) -> Option<FeedVideo> {
        let state = self.manager.state();
        self.cache
            .find_video(id)
            .or_else(|| state.watch_later_videos().find(|v| v.video_id == id))
            .or_else(|| {
                state
                    .favorite_videos
                    .values()
                    .filter(|mark| mark.starred)
                    .filter_map(|mark| mark.video.as_ref())
                    .find(|v| v.video_id == id)
            })
            .cloned()
    }

    fn card(&self, card: &RankedVideo, reason: bool) -> Value {
        let video = &card.item;
        let state = self.manager.state();
        let mut value = json!({
            "id": video.video_id,
            "url": video.watch_url(),
            "title": video.title,
            "channel_id": video.channel_id,
            "channel": video.channel_name,
            "thumbnail": video.thumbnail_url,
            "published": video.published_text,
            "views": video.view_count_text,
            "duration": video.duration_seconds,
            "live": video.is_live,
            "premiere": video.is_upcoming_premiere,
            "short": video.is_short,
            "viewed": card.status == WatchStatus::Viewed,
            "percent": match card.status {
                WatchStatus::InProgress { percent } => Some(percent),
                _ => None,
            },
            "reason": reason.then(|| card.label()),
            "later": state.is_watch_later(&video.video_id),
            "starred": state.is_favorite(&video.video_id),
            "taste": match state
                .taste(&TasteTarget::Video(video.video_id.clone()))
                .map(|signal| signal.polarity)
            {
                Some(TastePolarity::More) => 1,
                Some(TastePolarity::Less) => -1,
                _ => 0,
            },
        });
        if let Some(id) = &video.channel_id {
            let prefs = state.channel(id);
            if video.channel_name.is_none() {
                value["channel"] = self.channel_name(id).into();
            }
            value["pinned"] = prefs.is_some_and(|p| p.pinned_favorite).into();
            value["muted"] = state.is_muted(id).into();
            value["groups"] = json!(prefs.map(|p| p.group_ids.clone()).unwrap_or_default());
        }
        value
    }

    fn navigation(&self, context: RankContext) -> Vec<Value> {
        let state = self.manager.state();
        let count = |feed: &FeedKind| {
            let mut query = FeedQuery::new(feed.clone(), &self.prefs);
            query.status = StatusFilter::Unwatched;
            let result = self.run(&query, context);
            result.items.len() + result.live.len()
        };
        let row = |section: &str, id: String, title: String, count: usize| json!({"section": section, "id": id, "title": title, "count": count});
        let mut rows = Vec::new();
        for id in ["for_me", "subscriptions", "watch_later", "favorites"] {
            if let Some(feed) = parse_feed(id) {
                rows.push(row("feeds", id.into(), self.title(&feed), count(&feed)));
            }
        }
        for group in state.active_groups() {
            rows.push(row(
                "groups",
                format!("group:{}", group.id),
                group.name.clone(),
                count(&FeedKind::Group(group.id.clone())),
            ));
        }
        for topic in state.active_saved_topics() {
            rows.push(row(
                "topics",
                format!("search:{}", topic.query),
                topic.query.clone(),
                count(&FeedKind::Search(topic.query.clone())),
            ));
        }
        let mut unwatched: HashMap<&str, usize> = HashMap::new();
        let mut seen = HashSet::new();
        for (_, video) in self.cache.entries() {
            if let Some(id) = &video.channel_id
                && seen.insert(&video.video_id)
                && watch_status(video, state) != WatchStatus::Viewed
            {
                *unwatched.entry(id).or_default() += 1;
            }
        }
        let unwatched = |id: &str| unwatched.get(id).copied().unwrap_or_default();
        for channel in state.channels.values().filter(|c| c.pinned_favorite) {
            rows.push(row(
                "pinned",
                format!("channel:{}", channel.channel_id),
                self.channel_name(&channel.channel_id),
                unwatched(&channel.channel_id),
            ));
        }
        for channel in &self.cache.channels {
            rows.push(row(
                "channels",
                format!("channel:{}", channel.channel_id),
                channel.name.clone(),
                unwatched(&channel.channel_id),
            ));
        }
        rows
    }

    fn view(&self, feed: &FeedKind, text: String, hour: u8, limit: usize) -> Value {
        let now = unix_now();
        let context = RankContext {
            now_unix: now,
            local_hour: hour.min(23),
        };
        let mut query = FeedQuery::new(feed.clone(), &self.prefs);
        query.text_filter = (!text.trim().is_empty()).then_some(text);
        let result = self.run(&query, context);
        let reason = matches!(feed, FeedKind::ForMe | FeedKind::Group(_));
        let cards = |list: &[RankedVideo], limit: usize| -> Vec<Value> {
            list.iter()
                .take(limit)
                .map(|card| self.card(card, reason))
                .collect()
        };
        let items = cards(&result.items, limit);
        let live = cards(&result.live, limit - items.len());
        let source = source_of(feed);
        let cached = source.as_ref().and_then(|key| self.cache.feed(key));
        json!({
            "title": self.title(feed),
            "items": items,
            "live": live,
            "total": result.items.len() + result.live.len(),
            "navigation": self.navigation(context),
            "prefs": self.prefs,
            "private": self.private,
            "damaged": self.damaged,
            "writable": self.writable(),
            "can_undo": self.manager.can_undo(),
            "has_more": cached.is_some_and(|feed| feed.continuation.is_some()),
            "loaded": cached.is_some(),
            "account_note": (source == Some(FeedKey::Subscriptions))
                .then(|| self.cache.account_note())
                .flatten(),
            "subscriptions_fresh": self.cache.is_fresh(&FeedKey::Subscriptions, now),
            "channels_fresh": self.cache.channels_fresh(now),
            "saved_topic": match feed {
                FeedKind::Search(text) => {
                    let text = normalize_keyword(text);
                    self.manager.state().active_saved_topics().any(|t| t.query == text)
                }
                _ => false,
            },
        })
    }

    fn triage(&self, action: CardAction, id: &str) -> Option<TriageAction> {
        let video = self.video(id)?;
        let state = self.manager.state();
        Some(match action {
            CardAction::Later => TriageAction::WatchLater {
                present: !state.is_watch_later(id),
                video,
                index: None,
            },
            CardAction::Star => TriageAction::Favorite {
                starred: !state.is_favorite(id),
                video,
            },
            CardAction::Viewed => TriageAction::MarkViewed {
                video_id: id.to_owned(),
                state: if watch_status(&video, state) == WatchStatus::Viewed {
                    ViewedOverride::Unviewed
                } else {
                    ViewedOverride::Viewed
                },
            },
            CardAction::More => TriageAction::taste_for_video(&video, TastePolarity::More),
            CardAction::Less => TriageAction::taste_for_video(&video, TastePolarity::Less),
            CardAction::Hide => TriageAction::HideVideo {
                video_id: id.to_owned(),
                hidden: true,
            },
        })
    }
}

fn problem(text: &str) -> Value {
    json!({ "error": text })
}

/// The reply to a fetch whose session ended meanwhile. It shows nothing. Cookies
/// YouTube rotated on the way are still handed back: closing a page ends its
/// session and not the sign-in, and only the shell knows whether that is still
/// the one it lent.
fn outdated(rotated: &[WebCookie]) -> Value {
    if rotated.is_empty() {
        json!({})
    } else {
        json!({ "rotated": rotated })
    }
}

fn read(
    client: &YoutubeBrowseClient,
    key: &Option<FeedKey>,
    name: &str,
    token: Option<&str>,
    private: bool,
    cookies: &[WebCookie],
) -> Result<BrowsePage, BrowseError> {
    let identity = if private {
        BrowseIdentity::PrivateSession
    } else if cookies.is_empty() {
        BrowseIdentity::SignedOut
    } else {
        BrowseIdentity::Account(cookies)
    };
    match key {
        None => client.fetch_channels(identity, token),
        Some(FeedKey::Subscriptions) => client.fetch_subscriptions(identity, token),
        Some(FeedKey::Search(query)) => client.search_youtube(identity, query, token),
        Some(FeedKey::Channel(id)) => client.fetch_channel_videos(identity, id, token, Some(name)),
    }
}

const NOT_SAVED: &str = "Could not save YouTube changes";
const NOT_VALID: &str = "That YouTube request is not valid.";

impl YoutubePage {
    #[must_use]
    pub fn new(directory: impl Into<PathBuf>, private: bool) -> Self {
        Self::with_client(directory, private, YoutubeBrowseClient::default())
    }

    fn with_client(
        directory: impl Into<PathBuf>,
        private: bool,
        client: YoutubeBrowseClient,
    ) -> Self {
        let store = YoutubeManagerStore::new(directory);
        Self {
            model: Mutex::new(Model::open(&store, private, 0)),
            #[cfg(test)]
            channel_known: Mutex::default(),
            store,
            client,
        }
    }

    fn model(&self) -> MutexGuard<'_, Model> {
        self.model.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Answer one JSON request. A refusal is `{"error": "text for the user"}`.
    #[must_use]
    pub fn request(&self, request: &[u8]) -> Value {
        let Ok(request) = serde_json::from_slice::<Request>(request) else {
            return problem(NOT_VALID);
        };
        match request {
            Request::Session { private, session } => {
                let mut model = self.model();
                *model = Model::open(&self.store, private, session);
                json!({})
            }
            Request::Forget { session } => {
                let mut model = self.model();
                model.epoch = session;
                model.channel = None;
                model.from_disk = false;
                model.cache = FeedCache::default();
                // The saved copy goes even in a private session.
                match self.store.save_feed_cache(&model.cache, false) {
                    Ok(_) => json!({}),
                    Err(_) => problem("Could not clear the saved YouTube feed"),
                }
            }
            Request::Account { channel, session } => {
                let mut model = self.model();
                let channel = channel.as_deref().and_then(AccountChannel::parse);
                let owner = channel.as_ref().map_or("", |channel| channel.lists());
                if model.epoch == session
                    && std::mem::take(&mut model.from_disk)
                    && !model.cache.owner().is_empty()
                    && model.cache.owner() != owner
                {
                    model.cache = FeedCache::default();
                    // Not shown in any case; the next list that is saved replaces it.
                    let _ = self.store.save_feed_cache(&model.cache, model.private);
                }
                json!({})
            }
            Request::View {
                feed,
                text,
                hour,
                limit,
            } => match parse_feed(&feed) {
                Some(feed) => self.model().view(&feed, text, hour, limit),
                None => problem(NOT_VALID),
            },
            Request::Fetch {
                feed,
                more,
                cookies,
                channel,
                session,
            } => {
                let channel = channel.as_deref().and_then(AccountChannel::parse);
                self.fetch(&feed, more, cookies, channel, session)
            }
            Request::Prefs { prefs } => {
                let mut model = self.model();
                model.prefs = prefs.clone();
                self.edit(&mut model, |state| state.set_view_prefs(prefs, unix_now()))
            }
            Request::Triage { action, video_id } => {
                let mut model = self.model();
                let action = model.triage(action, &video_id);
                self.apply(&mut model, action)
            }
            Request::Channel {
                action,
                channel_id,
                group_id,
            } => self.channel(action, &channel_id, group_id),
            Request::HideKeyword { keyword } => {
                let action = (!normalize_keyword(&keyword).is_empty()).then_some(
                    TriageAction::HideKeyword {
                        keyword,
                        hidden: true,
                    },
                );
                self.apply(&mut self.model(), action)
            }
            Request::Topic { query } => {
                let mut model = self.model();
                let query = normalize_keyword(&query);
                self.edit(&mut model, |state| {
                    let saved = state
                        .active_saved_topics()
                        .find(|topic| topic.query == query)
                        .map(|topic| topic.id.clone());
                    if let Some(id) = saved {
                        state.remove_saved_topic(&id, unix_now());
                    } else {
                        state.add_saved_topic(&query, None, unix_now());
                    }
                })
            }
            Request::Undo => {
                let mut model = self.model();
                if model.manager.undo(unix_now()).is_none() {
                    return json!({});
                }
                if model.save(&self.store) {
                    json!({"toast": "Undone"})
                } else {
                    problem(NOT_SAVED)
                }
            }
            Request::ClearWatched => {
                let mut model = self.model();
                let now = unix_now();
                model.manager.clear_watched(now);
                model.cache.forget_progress();
                match self.store.clear_watched(now) {
                    Ok(()) => json!({}),
                    Err(_) => problem("Could not clear what was watched on YouTube"),
                }
            }
            Request::Progress {
                url,
                position,
                duration,
                finished,
            } => {
                let Some(id) = youtube_video_id(&url) else {
                    return json!({"changed": false});
                };
                let mut model = self.model();
                // Before the record: what another copy has cleared must not go on in it.
                if !model.catch_up(&self.store) {
                    return problem("Could not save YouTube progress");
                }
                let channel = model.video(&id).and_then(|video| video.channel_id);
                let changed = model.manager.record_playback(
                    &id,
                    channel.as_deref(),
                    position,
                    duration,
                    finished,
                    unix_now(),
                );
                if changed && !model.save(&self.store) {
                    return problem("Could not save YouTube progress");
                }
                json!({ "changed": changed })
            }
        }
    }

    fn edit(
        &self,
        model: &mut Model,
        edit: impl FnOnce(&mut crate::youtube_manager::YoutubeUserState),
    ) -> Value {
        // A private or damaged state is read-only: the page keeps the choice in memory.
        if model.writable() && (model.manager.edit(edit).is_err() || !model.save(&self.store)) {
            return problem(NOT_SAVED);
        }
        json!({})
    }

    fn apply(&self, model: &mut Model, action: Option<TriageAction>) -> Value {
        let Some(action) = action else {
            return problem(NOT_VALID);
        };
        let label = action.label();
        match model.manager.apply(action, unix_now()) {
            Ok(true) if model.save(&self.store) => json!({ "toast": label }),
            Ok(false) => json!({}),
            _ => problem(NOT_SAVED),
        }
    }

    fn channel(&self, action: ChannelAction, id: &str, group: Option<String>) -> Value {
        if !is_channel_id(id) {
            return problem(NOT_VALID);
        }
        let mut model = self.model();
        let name = model.channel_name(id);
        let state = model.manager.state();
        let action = match action {
            ChannelAction::Pin => TriageAction::PinChannel {
                channel_id: id.to_owned(),
                name,
                pinned: !state.channel(id).is_some_and(|c| c.pinned_favorite),
            },
            ChannelAction::Mute => TriageAction::MuteChannel {
                channel_id: id.to_owned(),
                name,
                muted: !state.is_muted(id),
            },
            ChannelAction::Group => {
                let Some(group) = group.filter(|group| state.group(group).is_some()) else {
                    return problem(NOT_VALID);
                };
                return self.edit(&mut model, |state| {
                    state.edit_channel(id, &name, unix_now(), |prefs| {
                        if prefs.group_ids.contains(&group) {
                            prefs.group_ids.retain(|id| *id != group);
                        } else {
                            prefs.group_ids.push(group);
                        }
                    });
                });
            }
        };
        self.apply(&mut model, Some(action))
    }

    /// The channel to read the account's lists as. YouTube is asked when neither
    /// the shell nor this session knows. `None` in the first place when the
    /// session changed meanwhile, in the second when YouTube did not say.
    fn channel_of(
        &self,
        epoch: u64,
        kept: Option<AccountChannel>,
        client: &YoutubeBrowseClient,
        cookies: &[WebCookie],
        goes_on: bool,
    ) -> Option<Option<AccountChannel>> {
        {
            let mut model = self.model();
            if model.epoch != epoch {
                return None;
            }
            if kept.is_some() {
                model.channel = kept;
                self.drop_other_lists(&mut model);
            }
            // A list begun as an unknown channel goes on as it is. The next
            // refresh asks again.
            if model.channel.is_some() || (goes_on && model.cache.owner() == UNKNOWN_CHANNEL) {
                return Some(model.channel.clone());
            }
        }
        let found = client.fetch_active_channel(BrowseIdentity::Account(cookies));
        let mut model = self.model();
        if model.epoch != epoch {
            return None;
        }
        // Two requests may have asked at the same time: the first answer counts.
        if model.channel.is_none() {
            model.channel = found.ok();
            self.drop_other_lists(&mut model);
        }
        Some(model.channel.clone())
    }

    /// The channel is known: the lists of another one go at once, here and on the
    /// disk, whatever becomes of the request for its own.
    fn drop_other_lists(&self, model: &mut Model) {
        let Some(channel) = &model.channel else {
            return;
        };
        let owner = model.cache.owner();
        if owner.is_empty() || owner == channel.lists() {
            return;
        }
        model.cache.drop_account_lists();
        model.from_disk = false;
        // The whole cache is written, so what another copy has cleared goes first.
        model.catch_up(&self.store);
        let _ = self.store.save_feed_cache(&model.cache, model.private);
    }

    fn fetch(
        &self,
        feed: &str,
        more: bool,
        mut cookies: Vec<WebCookie>,
        kept: Option<AccountChannel>,
        epoch: u64,
    ) -> Value {
        // `None` is the subscribed-channels list.
        let key = if feed == "channels" {
            None
        } else {
            match parse_feed(feed).as_ref().and_then(source_of) {
                Some(key) => Some(key),
                None => return problem(NOT_VALID),
            }
        };
        let of_account = matches!(key, None | Some(FeedKey::Subscriptions));
        let next_page = |model: &Model| {
            key.as_ref()
                .filter(|_| more)
                .and_then(|key| model.cache.feed(key))
                .and_then(|feed| feed.continuation.clone())
        };
        let (private, name, mut token) = {
            let model = self.model();
            if model.epoch != epoch {
                return json!({});
            }
            let token = next_page(&model);
            if more && token.is_none() {
                return json!({});
            }
            let name = match &key {
                Some(FeedKey::Channel(id)) => model.channel_name(id),
                _ => String::new(),
            };
            (model.private, name, token)
        };
        // Only the account's own lists are read as the account: YouTube could
        // record the rest in its history.
        if private || !of_account || !has_youtube_browse_sign_in(&cookies, unix_now() as u64) {
            cookies.clear();
        }
        let collected = Arc::new(Mutex::new(Vec::new()));
        let take_rotated =
            || std::mem::take(&mut *collected.lock().unwrap_or_else(PoisonError::into_inner));
        let mut client = self.client.clone().collecting_rotated(collected.clone());
        let mut rotated: Vec<WebCookie> = Vec::new();
        let mut channel = None;
        if !cookies.is_empty() {
            let known = kept.clone();
            let goes_on = more || key.is_none();
            let found = self.channel_of(epoch, known, &client, &cookies, goes_on);
            rotated.append(&mut take_rotated());
            let Some(found) = found else {
                return outdated(&rotated);
            };
            apply_cookie_updates(&mut cookies, &rotated, unix_now() as u64);
            client = client.with_channel(found.as_ref());
            channel = found;
            #[cfg(test)]
            if let Some(then) = self.channel_known.lock().unwrap().take() {
                then();
            }
        }
        let owner = channel.as_ref().map_or(UNKNOWN_CHANNEL, |c| c.lists());
        let mut first = !more;
        if of_account && more {
            let model = self.model();
            // The next page of another channel's list is no page of this one.
            first = model.cache.owner() != owner;
            token = next_page(&model).filter(|_| !first);
        }
        let mut signed = false;
        let mut error = None;
        let mut channels = Vec::new();
        for page_number in 0..MAX_CHANNEL_PAGES {
            // Before every request: the session may have ended while the last one was
            // answered, or while the lists of another channel were taken off the disk.
            if self.model().epoch != epoch {
                return outdated(&rotated);
            }
            let reply = read(&client, &key, &name, token.as_deref(), private, &cookies);
            rotated.append(&mut take_rotated());
            let mut page = match reply {
                Ok(page) => page,
                Err(failure) => {
                    error = Some(failure);
                    break;
                }
            };
            signed |= page.signed;
            apply_cookie_updates(&mut cookies, &page.rotated_cookies, unix_now() as u64);
            if key.is_none() {
                channels.append(&mut page.channels);
                if page.continuation.is_some() && page_number + 1 < MAX_CHANNEL_PAGES {
                    token = page.continuation;
                    continue;
                }
                // Stored as one page: a read that breaks off changes nothing.
                page.channels = std::mem::take(&mut channels);
                page.continuation = None;
            }
            let owner = of_account.then_some(owner);
            if !self.keep(epoch, key.as_ref(), &page, first, owner) {
                return outdated(&rotated);
            }
            break;
        }
        if self.model().epoch != epoch {
            return outdated(&rotated);
        }
        let signed_out = matches!(
            error,
            Some(BrowseError::SessionExpired { .. } | BrowseError::SignInRequired)
        );
        json!({
            "signed": signed,
            "rotated": rotated,
            // Only when the shell does not have it yet.
            "channel": channel
                .filter(|_| !signed_out)
                .filter(|channel| kept.as_ref() != Some(channel))
                .map(|channel| channel.to_text()),
            "signed_out": signed_out,
            "error": error.map(|error| error.user_message()),
        })
    }

    /// Store a reply. `false` when the session changed while it was read, or
    /// when a list of the account is not `owner`'s any more.
    fn keep(
        &self,
        epoch: u64,
        key: Option<&FeedKey>,
        page: &BrowsePage,
        first: bool,
        owner: Option<&str>,
    ) -> bool {
        let mut model = self.model();
        if model.epoch != epoch {
            return false;
        }
        if let Some(owner) = owner {
            let another = model.channel.as_ref().is_some_and(|c| c.lists() != owner);
            if another || (!first && model.cache.owner() != owner) {
                return false;
            }
            model.cache.claim(owner);
            model.from_disk = false;
        }
        // The whole cache is written, so what another copy has cleared goes first.
        model.catch_up(&self.store);
        match key {
            Some(key) => model.cache.store_page(key, page, first, unix_now()),
            None => model.cache.store_channels(page, first, unix_now()),
        }
        // The cache is only a copy: losing it costs one refresh.
        let _ = self.store.save_feed_cache(&model.cache, model.private);
        true
    }
}

#[cfg(test)]
#[path = "youtube_page_tests.rs"]
mod tests;
