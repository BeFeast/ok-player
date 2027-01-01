//! Local state of the YouTube manager: what the user decided, kept apart from
//! what YouTube last served.
//!
//! - [`YoutubeUserState`] is durable and sync-ready: versioned JSON
//!   (`version: 1`), written atomically to [`USER_STATE_FILE`]. Every record
//!   carries `updated_at_unix`, and removals stay as tombstones (`removed`,
//!   `starred: false`, [`ViewedOverride::Cleared`], [`TastePolarity::Neutral`],
//!   `hidden: false`), so two copies merge record by record with the newer
//!   change winning ([`YoutubeUserState::merge_from`]). Export and import use
//!   the same document ([`export_state_json`], [`import_state_json`]).
//! - [`FeedCache`] is ephemeral: the last fetched pages with their fetch
//!   times, in its own file ([`FEED_CACHE_FILE`]). Losing it costs one refresh.
//! - [`YoutubeManager`] wraps the state for one app session with an undo stack
//!   for triage actions. In a private session it is read-only: triage, watch
//!   metrics and both files are left untouched.
//!
//! Nothing here talks to YouTube.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::history::History;
use crate::youtube_access::youtube_video_id;
use crate::youtube_browse::{BrowsePage, FeedChannel, FeedVideo, is_channel_id, is_video_id};
use crate::youtube_channel::UNKNOWN_CHANNEL;
use crate::youtube_ranker::{DurationFilter, LiveMode, SortMode, StatusFilter};

pub const USER_STATE_VERSION: u32 = 1;
pub const FEED_CACHE_VERSION: u32 = 1;
pub const USER_STATE_FILE: &str = "youtube-manager.json";
pub const FEED_CACHE_FILE: &str = "youtube-feed-cache.json";

const MAX_STATE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 50_000;
const MAX_TEXT_CHARS: usize = 512;
const MAX_UNDO: usize = 100;
const MAX_CACHED_FEEDS: usize = 64;
const MAX_VIDEOS_PER_FEED: usize = 2_000;
const CACHE_MAX_AGE_SECS: i64 = 7 * 86_400;
/// A new playback of the same video after this gap counts as a rewatch.
const REWATCH_GAP_SECS: i64 = 30 * 60;
/// Watched at least this share: completed.
pub const COMPLETED_RATIO: f64 = 0.85;
/// Left before this share: an early abandon.
pub const EARLY_ABANDON_RATIO: f64 = 0.15;

/// A part of the local day, for time-of-day boosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DayPart {
    #[default]
    Any,
    Morning,
    Afternoon,
    Evening,
}

impl DayPart {
    /// 05–11 morning, 12–16 afternoon, otherwise evening.
    #[must_use]
    pub fn from_local_hour(hour: u8) -> Self {
        match hour {
            5..=11 => Self::Morning,
            12..=16 => Self::Afternoon,
            _ => Self::Evening,
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Any => "Any time",
            Self::Morning => "Morning",
            Self::Afternoon => "Afternoon",
            Self::Evening => "Evening",
        }
    }
}

/// Palette role a group's tag is drawn with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupColor {
    #[default]
    Accent,
    Info,
    Link,
    Success,
    Warning,
    Danger,
}

/// A named topic group (`News`, `Tech`, ... or the user's own).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicGroup {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub color: GroupColor,
    /// `-10..=10`; each step is two ranking points.
    #[serde(default)]
    pub weight: i8,
    #[serde(default)]
    pub preferred_time: DayPart,
    #[serde(default)]
    pub built_in: bool,
    #[serde(default)]
    pub removed: bool,
    #[serde(default)]
    pub updated_at_unix: i64,
}

/// What the user set for one channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelPrefs {
    pub channel_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub pinned_favorite: bool,
    #[serde(default)]
    pub group_ids: Vec<String>,
    /// `-3..=3`; each step is five ranking points.
    #[serde(default)]
    pub tier_boost: i8,
    #[serde(default)]
    pub muted: bool,
    /// Added by hand rather than from the account's subscriptions.
    #[serde(default)]
    pub manual_custom: bool,
    #[serde(default)]
    pub updated_at_unix: i64,
}

impl ChannelPrefs {
    /// The user follows this channel by their own choice: added it by hand,
    /// pinned it, ranked it or put it in a group. A record left behind by an
    /// undone pin (every setting back to its default) is not a follow.
    #[must_use]
    pub fn is_followed(&self) -> bool {
        self.manual_custom
            || self.pinned_favorite
            || self.tier_boost != 0
            || !self.group_ids.is_empty()
    }

    #[must_use]
    pub fn new(channel_id: &str, name: &str) -> Self {
        Self {
            channel_id: channel_id.to_owned(),
            name: name.to_owned(),
            pinned_favorite: false,
            group_ids: Vec::new(),
            tier_boost: 0,
            muted: false,
            manual_custom: false,
            updated_at_unix: 0,
        }
    }
}

/// A saved search whose results feed `For Me`, optionally under a group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTopic {
    pub id: String,
    pub query: String,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub removed: bool,
    #[serde(default)]
    pub updated_at_unix: i64,
}

/// One local Watch Later entry with the card as it was when saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchLaterEntry {
    pub video: FeedVideo,
    pub added_at_unix: i64,
    #[serde(default)]
    pub removed: bool,
    #[serde(default)]
    pub updated_at_unix: i64,
}

/// A starred video (`starred: false` is the tombstone of an unstar).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FavoriteMark {
    pub starred: bool,
    #[serde(default)]
    pub video: Option<FeedVideo>,
    #[serde(default)]
    pub updated_at_unix: i64,
}

/// The user's own verdict on whether a video is viewed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewedOverride {
    Viewed,
    Unviewed,
    /// No verdict: the derived status applies again.
    Cleared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewedMark {
    pub state: ViewedOverride,
    #[serde(default)]
    pub updated_at_unix: i64,
}

/// What a taste signal is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum TasteTarget {
    Video(String),
    Channel(String),
    Keyword(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TastePolarity {
    More,
    Less,
    /// Withdrawn signal (tombstone).
    Neutral,
}

/// An explicit `More like this` / `Less like this`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasteSignal {
    pub target: TasteTarget,
    pub polarity: TastePolarity,
    /// For a video signal: its channel, so related uploads move too.
    #[serde(default)]
    pub channel_id: Option<String>,
    /// For a video signal: salient title words.
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub updated_at_unix: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeywordMark {
    pub hidden: bool,
    #[serde(default)]
    pub updated_at_unix: i64,
}

/// What the player saw of one video, from OK Player's own history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoWatchMetrics {
    #[serde(default)]
    pub channel_id: Option<String>,
    /// The furthest share of the video ever reached, over all sessions: a
    /// brief reopen never lowers it.
    pub completion_ratio: f64,
    pub completed: bool,
    pub early_abandon: bool,
    pub watch_count: u32,
    pub last_watched_at_unix: i64,
    /// Last saved position, independent of the all-time peak on a rewatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_position_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewMode {
    #[default]
    List,
    Grid,
}

/// Persisted defaults of the YouTube tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewPrefs {
    pub view_mode: ViewMode,
    pub rail_visible: bool,
    pub hide_shorts: bool,
    pub live_mode: LiveMode,
    pub duration_filter: DurationFilter,
    pub status_filter: StatusFilter,
    pub sort_mode: SortMode,
    pub updated_at_unix: i64,
}

impl Default for ViewPrefs {
    fn default() -> Self {
        Self {
            view_mode: ViewMode::List,
            rail_visible: true,
            hide_shorts: true,
            live_mode: LiveMode::Separate,
            duration_filter: DurationFilter::Any,
            status_filter: StatusFilter::Unwatched,
            sort_mode: SortMode::ForMe,
            updated_at_unix: 0,
        }
    }
}

/// The durable, sync-ready user state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct YoutubeUserState {
    pub version: u32,
    pub groups: Vec<TopicGroup>,
    pub channels: BTreeMap<String, ChannelPrefs>,
    pub saved_topics: Vec<SavedTopic>,
    pub watch_later: Vec<WatchLaterEntry>,
    pub favorite_videos: BTreeMap<String, FavoriteMark>,
    pub manual_viewed: BTreeMap<String, ViewedMark>,
    pub taste_signals: Vec<TasteSignal>,
    pub hidden_videos: BTreeMap<String, KeywordMark>,
    pub hidden_keywords: BTreeMap<String, KeywordMark>,
    pub watch_metrics: BTreeMap<String, VideoWatchMetrics>,
    /// When the user last cleared what was watched. Older records in another copy
    /// of the state do not come back with a merge.
    pub watched_cleared_at_unix: i64,
    pub view_prefs: ViewPrefs,
}

/// Ids of the built-in groups.
pub const GROUP_NEWS: &str = "news";
pub const GROUP_TECH: &str = "tech";
pub const GROUP_MUSIC: &str = "music";
pub const GROUP_DEEP_DIVES: &str = "deep-dives";

fn built_in_group(id: &str, name: &str, color: GroupColor, preferred_time: DayPart) -> TopicGroup {
    TopicGroup {
        id: id.to_owned(),
        name: name.to_owned(),
        color,
        weight: 3,
        preferred_time,
        built_in: true,
        removed: false,
        updated_at_unix: 0,
    }
}

impl Default for YoutubeUserState {
    fn default() -> Self {
        Self {
            version: USER_STATE_VERSION,
            groups: vec![
                built_in_group(GROUP_NEWS, "News", GroupColor::Info, DayPart::Morning),
                built_in_group(GROUP_TECH, "Tech", GroupColor::Accent, DayPart::Any),
                built_in_group(GROUP_MUSIC, "Music", GroupColor::Success, DayPart::Any),
                built_in_group(
                    GROUP_DEEP_DIVES,
                    "Deep Dives",
                    GroupColor::Warning,
                    DayPart::Evening,
                ),
            ],
            channels: BTreeMap::new(),
            saved_topics: Vec::new(),
            watch_later: Vec::new(),
            favorite_videos: BTreeMap::new(),
            manual_viewed: BTreeMap::new(),
            taste_signals: Vec::new(),
            hidden_videos: BTreeMap::new(),
            hidden_keywords: BTreeMap::new(),
            watch_metrics: BTreeMap::new(),
            watched_cleared_at_unix: 0,
            view_prefs: ViewPrefs::default(),
        }
    }
}

/// Lower-case, trimmed, inner whitespace collapsed.
#[must_use]
pub fn normalize_keyword(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Most Russian texts write е for ё, and some do not. A word is the same word either way.
fn one_spelling(text: &str) -> String {
    text.to_lowercase().replace('ё', "е")
}

/// See [`YoutubeUserState::hidden_words`].
#[derive(Clone, Debug, Default)]
pub struct HiddenWords(Vec<String>);

impl HiddenWords {
    /// Whether one of them is anywhere in `text`.
    #[must_use]
    pub fn hide(&self, text: &str) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let text = one_spelling(text);
        self.0.iter().any(|word| text.contains(word.as_str()))
    }
}

const STOPWORDS: &[&str] = &[
    "this", "that", "with", "from", "your", "what", "when", "where", "have", "will", "about",
    "into", "they", "them", "than", "then", "just", "more", "most", "best", "video", "official",
    "full", "part", "episode", "live", "2025", "2026", "2027",
];

/// Up to five salient lower-case title words (four letters or more).
#[must_use]
pub fn title_keywords(title: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    title
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|word| word.chars().count() >= 4 && !STOPWORDS.contains(&word.as_str()))
        .filter(|word| seen.insert(word.clone()))
        .take(5)
        .collect()
}

impl YoutubeUserState {
    /// Groups that are not removed, in stored order.
    pub fn active_groups(&self) -> impl Iterator<Item = &TopicGroup> {
        self.groups.iter().filter(|group| !group.removed)
    }

    #[must_use]
    pub fn group(&self, id: &str) -> Option<&TopicGroup> {
        self.active_groups().find(|group| group.id == id)
    }

    /// Add a custom group; returns its id.
    pub fn add_group(
        &mut self,
        name: &str,
        color: GroupColor,
        weight: i8,
        preferred_time: DayPart,
        now: i64,
    ) -> String {
        let id = format!("g-{}", uuid::Uuid::new_v4().simple());
        self.groups.push(TopicGroup {
            id: id.clone(),
            name: clip_text(name),
            color,
            weight: weight.clamp(-10, 10),
            preferred_time,
            built_in: false,
            removed: false,
            updated_at_unix: now,
        });
        id
    }

    /// Replace a group's settings (matched by id). Returns whether it existed.
    pub fn update_group(&mut self, group: TopicGroup, now: i64) -> bool {
        let Some(slot) = self.groups.iter_mut().find(|g| g.id == group.id) else {
            return false;
        };
        *slot = TopicGroup {
            name: clip_text(&group.name),
            weight: group.weight.clamp(-10, 10),
            updated_at_unix: now,
            ..group
        };
        true
    }

    pub fn remove_group(&mut self, id: &str, now: i64) -> bool {
        match self.groups.iter_mut().find(|g| g.id == id && !g.removed) {
            Some(group) => {
                group.removed = true;
                group.updated_at_unix = now;
                true
            }
            None => false,
        }
    }

    #[must_use]
    pub fn channel(&self, channel_id: &str) -> Option<&ChannelPrefs> {
        self.channels.get(channel_id)
    }

    #[must_use]
    pub fn is_muted(&self, channel_id: &str) -> bool {
        self.channel(channel_id).is_some_and(|prefs| prefs.muted)
    }

    /// Change one channel's settings, creating its record if needed.
    pub fn edit_channel(
        &mut self,
        channel_id: &str,
        name: &str,
        now: i64,
        edit: impl FnOnce(&mut ChannelPrefs),
    ) -> bool {
        if !is_channel_id(channel_id) {
            return false;
        }
        let prefs = self
            .channels
            .entry(channel_id.to_owned())
            .or_insert_with(|| ChannelPrefs::new(channel_id, name));
        if prefs.name.is_empty() {
            prefs.name = clip_text(name);
        }
        edit(prefs);
        prefs.tier_boost = prefs.tier_boost.clamp(-3, 3);
        prefs.updated_at_unix = now;
        true
    }

    /// Track a channel that is not among the account's subscriptions.
    pub fn add_custom_channel(&mut self, channel_id: &str, name: &str, now: i64) -> bool {
        self.edit_channel(channel_id, name, now, |prefs| prefs.manual_custom = true)
    }

    /// Save a search query as a topic; returns its id.
    pub fn add_saved_topic(
        &mut self,
        query: &str,
        group_id: Option<&str>,
        now: i64,
    ) -> Option<String> {
        let query = normalize_keyword(query);
        if query.is_empty() || query.chars().count() > crate::youtube_browse::MAX_QUERY_CHARS {
            return None;
        }
        if let Some(existing) = self.saved_topics.iter_mut().find(|t| t.query == query) {
            existing.removed = false;
            existing.group_id = group_id.map(str::to_owned);
            existing.updated_at_unix = now;
            return Some(existing.id.clone());
        }
        let id = format!("t-{}", uuid::Uuid::new_v4().simple());
        self.saved_topics.push(SavedTopic {
            id: id.clone(),
            query,
            group_id: group_id.map(str::to_owned),
            removed: false,
            updated_at_unix: now,
        });
        Some(id)
    }

    pub fn remove_saved_topic(&mut self, id: &str, now: i64) -> bool {
        match self
            .saved_topics
            .iter_mut()
            .find(|t| t.id == id && !t.removed)
        {
            Some(topic) => {
                topic.removed = true;
                topic.updated_at_unix = now;
                true
            }
            None => false,
        }
    }

    pub fn active_saved_topics(&self) -> impl Iterator<Item = &SavedTopic> {
        self.saved_topics.iter().filter(|topic| !topic.removed)
    }

    /// Active Watch Later cards, in order.
    pub fn watch_later_videos(&self) -> impl Iterator<Item = &FeedVideo> {
        self.watch_later
            .iter()
            .filter(|entry| !entry.removed)
            .map(|entry| &entry.video)
    }

    fn watch_later_index(&self, video_id: &str) -> Option<usize> {
        self.watch_later
            .iter()
            .filter(|entry| !entry.removed)
            .position(|entry| entry.video.video_id == video_id)
    }

    #[must_use]
    pub fn is_watch_later(&self, video_id: &str) -> bool {
        self.watch_later_index(video_id).is_some()
    }

    #[must_use]
    pub fn is_favorite(&self, video_id: &str) -> bool {
        self.favorite_videos
            .get(video_id)
            .is_some_and(|mark| mark.starred)
    }

    /// Whether OK Player's own history counts the video as watched to the end
    /// (played to its end or past [`COMPLETED_RATIO`]).
    #[must_use]
    pub fn is_completed(&self, video_id: &str) -> bool {
        self.watch_metrics
            .get(video_id)
            .is_some_and(|metrics| metrics.completed)
    }

    /// The user's verdict for a video; `None` when there is none.
    #[must_use]
    pub fn viewed_override(&self, video_id: &str) -> Option<ViewedOverride> {
        self.manual_viewed
            .get(video_id)
            .map(|mark| mark.state)
            .filter(|state| *state != ViewedOverride::Cleared)
    }

    /// The words that the viewer does not want to see in a title, to hold against many videos.
    #[must_use]
    pub fn hidden_words(&self) -> HiddenWords {
        HiddenWords(self.hidden_keywords().map(one_spelling).collect())
    }

    /// Active hidden keywords.
    pub fn hidden_keywords(&self) -> impl Iterator<Item = &str> {
        self.hidden_keywords
            .iter()
            .filter(|(_, mark)| mark.hidden)
            .map(|(keyword, _)| keyword.as_str())
    }

    /// Signals that are not withdrawn.
    pub fn active_taste_signals(&self) -> impl Iterator<Item = &TasteSignal> {
        self.taste_signals
            .iter()
            .filter(|signal| signal.polarity != TastePolarity::Neutral)
    }

    #[must_use]
    pub fn taste(&self, target: &TasteTarget) -> Option<&TasteSignal> {
        self.taste_signals
            .iter()
            .find(|signal| &signal.target == target)
    }

    /// Record one playback observation of a video. A new playback after a
    /// 30-minute gap counts as another watch. The completion ratio keeps its
    /// peak across sessions, so reopening a half-watched video for a moment
    /// leaves it in progress instead of turning it into an early abandon.
    pub fn record_watch(
        &mut self,
        video_id: &str,
        channel_id: Option<&str>,
        position: f64,
        duration: f64,
        finished: bool,
        at_unix: i64,
    ) -> bool {
        if !is_video_id(video_id) || !position.is_finite() || !duration.is_finite() {
            return false;
        }
        let ratio = if finished {
            1.0
        } else if duration > 0.0 {
            // Four decimals keep the JSON short and its round trip exact.
            ((position / duration).clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0
        } else {
            return false;
        };
        let channel_id = channel_id.filter(|id| is_channel_id(id)).map(str::to_owned);
        let clears_unviewed = finished
            && self.manual_viewed.get(video_id).is_some_and(|mark| {
                mark.state == ViewedOverride::Unviewed && mark.updated_at_unix <= at_unix
            });
        let metrics = self
            .watch_metrics
            .entry(video_id.to_owned())
            .or_insert(VideoWatchMetrics {
                channel_id: None,
                completion_ratio: 0.0,
                completed: false,
                early_abandon: false,
                watch_count: 0,
                last_watched_at_unix: i64::MIN,
                last_position_ms: None,
            });
        let position_ms = (position * 1000.).round() as u64;
        let peak = metrics.completion_ratio;
        let crossed = [
            crate::youtube_ranker::STARTED_RATIO,
            EARLY_ABANDON_RATIO,
            COMPLETED_RATIO,
        ]
        .into_iter()
        .any(|threshold| peak < threshold && ratio >= threshold);
        // A paused timer must not manufacture a rewatch after the session gap.
        if metrics.watch_count > 0
            && metrics
                .last_position_ms
                .is_some_and(|last| last.abs_diff(position_ms) < 5000)
            && ((ratio - peak) * 10_000.).round() < 100.
            && !crossed
            && (!finished || peak >= 1.)
            && !clears_unviewed
            && (channel_id.is_none() || channel_id == metrics.channel_id)
        {
            return false;
        }
        metrics.last_position_ms = Some(position_ms);
        let new_session = metrics.watch_count == 0
            || at_unix.saturating_sub(metrics.last_watched_at_unix) >= REWATCH_GAP_SECS;
        if new_session {
            metrics.watch_count = metrics.watch_count.saturating_add(1);
        }
        metrics.completion_ratio = metrics.completion_ratio.max(ratio);
        metrics.completed =
            metrics.completed || finished || metrics.completion_ratio >= COMPLETED_RATIO;
        metrics.early_abandon = early_abandon(metrics);
        metrics.last_watched_at_unix = metrics.last_watched_at_unix.max(at_unix);
        if channel_id.is_some() {
            metrics.channel_id = channel_id;
        }
        if clears_unviewed {
            self.manual_viewed.insert(
                video_id.to_owned(),
                ViewedMark {
                    state: ViewedOverride::Cleared,
                    updated_at_unix: at_unix,
                },
            );
        }
        true
    }

    /// Fill watch metrics from OK Player's history: every YouTube entry newer
    /// than what the metrics already hold. `channel_of` names a video's
    /// channel when it is known (for example from the feed cache).
    pub fn ingest_history(
        &mut self,
        history: &History,
        channel_of: impl Fn(&str) -> Option<String>,
    ) -> usize {
        let mut changed = 0;
        for (key, entry) in &history.files {
            let Some(video_id) = youtube_video_id(key) else {
                continue;
            };
            let newer = self
                .watch_metrics
                .get(&video_id)
                .is_none_or(|metrics| entry.updated_at_unix > metrics.last_watched_at_unix);
            if !newer {
                continue;
            }
            let channel = channel_of(&video_id);
            if self.record_watch(
                &video_id,
                channel.as_deref(),
                entry.position,
                entry.duration,
                entry.finished,
                entry.updated_at_unix,
            ) {
                changed += 1;
            }
        }
        changed
    }

    /// Forget what was watched: how far each video got and the user's viewed
    /// verdicts. Lists, tastes and filters stay. `false` when there was nothing.
    pub fn clear_watched(&mut self, now: i64) -> bool {
        let had = !self.watch_metrics.is_empty() || !self.manual_viewed.is_empty();
        self.watched_cleared_at_unix = self.watched_cleared_at_unix.max(now);
        self.drop_cleared();
        // A record from a clock that ran ahead goes too.
        self.watch_metrics.clear();
        self.manual_viewed.clear();
        had
    }

    /// Drop the watch records from before the last clearing.
    fn drop_cleared(&mut self) {
        let cleared = self.watched_cleared_at_unix;
        self.watch_metrics
            .retain(|_, metrics| metrics.last_watched_at_unix > cleared);
        self.manual_viewed
            .retain(|_, mark| mark.updated_at_unix > cleared);
    }

    pub fn set_view_prefs(&mut self, prefs: ViewPrefs, now: i64) {
        self.view_prefs = ViewPrefs {
            updated_at_unix: now,
            ..prefs
        };
    }

    /// Merge another copy of the state into this one, record by record; the
    /// record with the newer `updated_at_unix` wins (this copy on a tie).
    pub fn merge_from(&mut self, mut other: Self) -> MergeSummary {
        let mut summary = MergeSummary::default();

        if self.watched_cleared_at_unix != other.watched_cleared_at_unix {
            let cleared = self
                .watched_cleared_at_unix
                .max(other.watched_cleared_at_unix);
            for state in [&mut *self, &mut other] {
                state.watched_cleared_at_unix = cleared;
                state.drop_cleared();
            }
        }

        for group in other.groups {
            match self.groups.iter_mut().find(|g| g.id == group.id) {
                Some(mine) if group.updated_at_unix > mine.updated_at_unix => {
                    *mine = group;
                    summary.groups += 1;
                }
                Some(_) => {}
                None => {
                    self.groups.push(group);
                    summary.groups += 1;
                }
            }
        }
        for (id, prefs) in other.channels {
            if newer_entry(
                self.channels.get(&id).map(|p| p.updated_at_unix),
                prefs.updated_at_unix,
            ) {
                self.channels.insert(id, prefs);
                summary.channels += 1;
            }
        }
        for topic in other.saved_topics {
            // Two devices that saved the same query made different ids: the
            // query is the identity, and both copies settle on the smaller id.
            let query = normalize_keyword(&topic.query);
            match self
                .saved_topics
                .iter_mut()
                .find(|t| t.id == topic.id || normalize_keyword(&t.query) == query)
            {
                Some(mine) => {
                    let merged = merge_saved_topic(mine, &topic);
                    if merged != *mine {
                        *mine = merged;
                        summary.saved_topics += 1;
                    }
                }
                None => {
                    self.saved_topics.push(SavedTopic { query, ..topic });
                    summary.saved_topics += 1;
                }
            }
        }
        for entry in other.watch_later {
            match self
                .watch_later
                .iter_mut()
                .find(|mine| mine.video.video_id == entry.video.video_id)
            {
                Some(mine) if entry.updated_at_unix > mine.updated_at_unix => {
                    *mine = entry;
                    summary.watch_later += 1;
                }
                Some(_) => {}
                None => {
                    self.watch_later.push(entry);
                    summary.watch_later += 1;
                }
            }
        }
        for (id, mark) in other.favorite_videos {
            if newer_entry(
                self.favorite_videos.get(&id).map(|m| m.updated_at_unix),
                mark.updated_at_unix,
            ) {
                self.favorite_videos.insert(id, mark);
                summary.favorites += 1;
            }
        }
        for (id, mark) in other.manual_viewed {
            if newer_entry(
                self.manual_viewed.get(&id).map(|m| m.updated_at_unix),
                mark.updated_at_unix,
            ) {
                self.manual_viewed.insert(id, mark);
                summary.viewed += 1;
            }
        }
        for signal in other.taste_signals {
            match self
                .taste_signals
                .iter_mut()
                .find(|s| s.target == signal.target)
            {
                Some(mine) if signal.updated_at_unix > mine.updated_at_unix => {
                    *mine = signal;
                    summary.taste_signals += 1;
                }
                Some(_) => {}
                None => {
                    self.taste_signals.push(signal);
                    summary.taste_signals += 1;
                }
            }
        }
        for (id, mark) in other.hidden_videos {
            if newer_entry(
                self.hidden_videos.get(&id).map(|m| m.updated_at_unix),
                mark.updated_at_unix,
            ) {
                self.hidden_videos.insert(id, mark);
                summary.hidden_videos += 1;
            }
        }
        for (keyword, mark) in other.hidden_keywords {
            if newer_entry(
                self.hidden_keywords
                    .get(&keyword)
                    .map(|m| m.updated_at_unix),
                mark.updated_at_unix,
            ) {
                self.hidden_keywords.insert(keyword, mark);
                summary.hidden_keywords += 1;
            }
        }
        for (id, metrics) in other.watch_metrics {
            let merged = match self.watch_metrics.get(&id) {
                Some(mine) => merge_watch_metrics(mine, &metrics),
                None => metrics,
            };
            if self.watch_metrics.get(&id) != Some(&merged) {
                self.watch_metrics.insert(id, merged);
                summary.watch_metrics += 1;
            }
        }
        if other.view_prefs.updated_at_unix > self.view_prefs.updated_at_unix {
            self.view_prefs = other.view_prefs;
            summary.view_prefs = true;
        }
        summary
    }

    /// Drop records with invalid ids or oversized text, and refuse documents
    /// that are too large to be a real state.
    fn normalize(&mut self) -> Result<(), ImportError> {
        if self.version != USER_STATE_VERSION {
            return Err(ImportError::UnsupportedVersion(self.version));
        }
        let counts = [
            self.groups.len(),
            self.channels.len(),
            self.saved_topics.len(),
            self.watch_later.len(),
            self.favorite_videos.len(),
            self.manual_viewed.len(),
            self.taste_signals.len(),
            self.hidden_videos.len(),
            self.hidden_keywords.len(),
            self.watch_metrics.len(),
        ];
        if counts.iter().any(|count| *count > MAX_ENTRIES) {
            return Err(ImportError::TooLarge);
        }
        let mut seen = HashSet::new();
        self.groups
            .retain(|g| !g.id.is_empty() && g.id.len() <= 64 && seen.insert(g.id.clone()));
        for group in &mut self.groups {
            group.name = clip_text(&group.name);
            group.weight = group.weight.clamp(-10, 10);
        }
        self.channels
            .retain(|id, prefs| is_channel_id(id) && prefs.channel_id == *id);
        for prefs in self.channels.values_mut() {
            prefs.name = clip_text(&prefs.name);
            prefs.tier_boost = prefs.tier_boost.clamp(-3, 3);
        }
        let mut topics: Vec<SavedTopic> = Vec::with_capacity(self.saved_topics.len());
        for mut topic in std::mem::take(&mut self.saved_topics) {
            topic.query = normalize_keyword(&topic.query);
            if topic.id.is_empty()
                || topic.id.len() > 64
                || topic.query.is_empty()
                || topic.query.chars().count() > MAX_TEXT_CHARS
            {
                continue;
            }
            match topics
                .iter_mut()
                .find(|t| t.id == topic.id || t.query == topic.query)
            {
                Some(kept) => *kept = merge_saved_topic(kept, &topic),
                None => topics.push(topic),
            }
        }
        self.saved_topics = topics;
        let mut seen = HashSet::new();
        self.watch_later
            .retain(|e| is_video_id(&e.video.video_id) && seen.insert(e.video.video_id.clone()));
        self.favorite_videos.retain(|id, _| is_video_id(id));
        // Earlier versions kept the account's progress with the card.
        for entry in &mut self.watch_later {
            entry.video.yt_watched_percent = None;
        }
        for video in self
            .favorite_videos
            .values_mut()
            .filter_map(|mark| mark.video.as_mut())
        {
            video.yt_watched_percent = None;
        }
        self.manual_viewed.retain(|id, _| is_video_id(id));
        let mut signals: Vec<TasteSignal> = Vec::with_capacity(self.taste_signals.len());
        for mut signal in std::mem::take(&mut self.taste_signals) {
            if let TasteTarget::Keyword(word) = &mut signal.target {
                *word = normalize_keyword(word);
            }
            let valid = match &signal.target {
                TasteTarget::Video(id) => is_video_id(id),
                TasteTarget::Channel(id) => is_channel_id(id),
                TasteTarget::Keyword(word) => {
                    !word.is_empty() && word.chars().count() <= MAX_TEXT_CHARS
                }
            };
            if !valid {
                continue;
            }
            signal.keywords = signal
                .keywords
                .iter()
                .map(|k| normalize_keyword(k))
                .filter(|k| !k.is_empty() && k.chars().count() <= MAX_TEXT_CHARS)
                .take(8)
                .collect();
            match signals.iter_mut().find(|s| s.target == signal.target) {
                Some(kept) if signal.updated_at_unix > kept.updated_at_unix => *kept = signal,
                Some(_) => {}
                None => signals.push(signal),
            }
        }
        self.taste_signals = signals;
        self.hidden_videos.retain(|id, _| is_video_id(id));
        let mut keywords: BTreeMap<String, KeywordMark> = BTreeMap::new();
        for (keyword, mark) in std::mem::take(&mut self.hidden_keywords) {
            let keyword = normalize_keyword(&keyword);
            if keyword.is_empty() || keyword.chars().count() > MAX_TEXT_CHARS {
                continue;
            }
            if keywords
                .get(&keyword)
                .is_none_or(|kept| mark.updated_at_unix > kept.updated_at_unix)
            {
                keywords.insert(keyword, mark);
            }
        }
        self.hidden_keywords = keywords;
        self.watch_metrics.retain(|id, m| {
            is_video_id(id)
                && m.completion_ratio.is_finite()
                && (0.0..=1.0).contains(&m.completion_ratio)
        });
        Ok(())
    }
}

fn newer_entry(mine: Option<i64>, theirs: i64) -> bool {
    mine.is_none_or(|mine| theirs > mine)
}

fn early_abandon(metrics: &VideoWatchMetrics) -> bool {
    !metrics.completed && metrics.completion_ratio < EARLY_ABANDON_RATIO
}

/// Two devices' metrics for one video. Each field only moves forward:
/// completion is sticky, the peak ratio, the watch count and the last watch
/// time take the larger side, and a known channel is never dropped.
fn merge_watch_metrics(mine: &VideoWatchMetrics, theirs: &VideoWatchMetrics) -> VideoWatchMetrics {
    let theirs_newer = theirs.last_watched_at_unix > mine.last_watched_at_unix;
    let (newer, older) = if theirs_newer {
        (theirs, mine)
    } else {
        (mine, theirs)
    };
    let mut merged = VideoWatchMetrics {
        channel_id: newer
            .channel_id
            .clone()
            .or_else(|| older.channel_id.clone()),
        completion_ratio: mine.completion_ratio.max(theirs.completion_ratio),
        completed: mine.completed || theirs.completed,
        early_abandon: false,
        watch_count: mine.watch_count.max(theirs.watch_count),
        last_watched_at_unix: newer.last_watched_at_unix,
        last_position_ms: newer.last_position_ms,
    };
    merged.early_abandon = early_abandon(&merged);
    merged
}

/// Two copies of one saved topic (same id or same query): the newer change
/// wins (`mine` on a tie) and both settle on the smaller id.
fn merge_saved_topic(mine: &SavedTopic, theirs: &SavedTopic) -> SavedTopic {
    let winner = if theirs.updated_at_unix > mine.updated_at_unix {
        theirs
    } else {
        mine
    };
    SavedTopic {
        id: mine.id.as_str().min(theirs.id.as_str()).to_owned(),
        query: normalize_keyword(&winner.query),
        ..winner.clone()
    }
}

fn clip_text(text: &str) -> String {
    text.trim().chars().take(MAX_TEXT_CHARS).collect()
}

/// How many records of each kind an import or merge took.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MergeSummary {
    pub groups: usize,
    pub channels: usize,
    pub saved_topics: usize,
    pub watch_later: usize,
    pub favorites: usize,
    pub viewed: usize,
    pub taste_signals: usize,
    pub hidden_videos: usize,
    pub hidden_keywords: usize,
    pub watch_metrics: usize,
    pub view_prefs: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportMode {
    /// Record-by-record, newer change wins.
    Merge,
    /// The imported document replaces the local state.
    Replace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportError {
    TooLarge,
    InvalidJson,
    UnsupportedVersion(u32),
}

/// The user state as a JSON document for export or sync.
#[must_use]
pub fn export_state_json(state: &YoutubeUserState) -> String {
    serde_json::to_string_pretty(state).unwrap_or_else(|_| String::from("{}"))
}

/// Read an exported document into `state`.
pub fn import_state_json(
    state: &mut YoutubeUserState,
    json: &str,
    mode: ImportMode,
) -> Result<MergeSummary, ImportError> {
    if json.len() > MAX_STATE_BYTES {
        return Err(ImportError::TooLarge);
    }
    let raw: serde_json::Value =
        serde_json::from_str(json).map_err(|_| ImportError::InvalidJson)?;
    let version = raw
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    if version != u64::from(USER_STATE_VERSION) {
        return Err(ImportError::UnsupportedVersion(
            u32::try_from(version).unwrap_or(u32::MAX),
        ));
    }
    let mut incoming: YoutubeUserState =
        serde_json::from_value(raw).map_err(|_| ImportError::InvalidJson)?;
    incoming.normalize()?;
    match mode {
        ImportMode::Replace => {
            let summary = MergeSummary {
                groups: incoming.groups.len(),
                channels: incoming.channels.len(),
                saved_topics: incoming.saved_topics.len(),
                watch_later: incoming.watch_later.len(),
                favorites: incoming.favorite_videos.len(),
                viewed: incoming.manual_viewed.len(),
                taste_signals: incoming.taste_signals.len(),
                hidden_videos: incoming.hidden_videos.len(),
                hidden_keywords: incoming.hidden_keywords.len(),
                watch_metrics: incoming.watch_metrics.len(),
                view_prefs: true,
            };
            *state = incoming;
            Ok(summary)
        }
        ImportMode::Merge => {
            let mut merged = state.clone();
            // A clearing counts between copies of the player that share a profile. The viewer chose
            // this file for what is in it, and it takes nothing away here.
            incoming.watched_cleared_at_unix = merged.watched_cleared_at_unix;
            let summary = merged.merge_from(incoming);
            merged.normalize()?;
            if export_state_json(&merged).len() > MAX_STATE_BYTES {
                return Err(ImportError::TooLarge);
            }
            *state = merged;
            Ok(summary)
        }
    }
}

// ---- triage and undo -----------------------------------------------------

/// One keyboard triage action. Each is undoable with `Z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriageAction {
    /// `M`: set or clear the user's viewed verdict.
    MarkViewed {
        video_id: String,
        state: ViewedOverride,
    },
    /// `L`: add to or remove from local Watch Later. `index` places a re-add
    /// (undo of a removal) back where it was.
    WatchLater {
        video: FeedVideo,
        present: bool,
        index: Option<usize>,
    },
    /// `S`: star or unstar a video.
    Favorite {
        video: FeedVideo,
        starred: bool,
    },
    /// Pin a channel to the favourites.
    PinChannel {
        channel_id: String,
        name: String,
        pinned: bool,
    },
    /// `+` / `-`: more or less like this.
    Taste {
        target: TasteTarget,
        polarity: TastePolarity,
        channel_id: Option<String>,
        keywords: Vec<String>,
    },
    HideVideo {
        video_id: String,
        hidden: bool,
    },
    MuteChannel {
        channel_id: String,
        name: String,
        muted: bool,
    },
    HideKeyword {
        keyword: String,
        hidden: bool,
    },
}

impl TriageAction {
    /// `+` / `-` on a video card: the signal carries the channel and title words.
    #[must_use]
    pub fn taste_for_video(video: &FeedVideo, polarity: TastePolarity) -> Self {
        Self::Taste {
            target: TasteTarget::Video(video.video_id.clone()),
            polarity,
            channel_id: video.channel_id.clone(),
            keywords: title_keywords(&video.title),
        }
    }

    /// Short toast text.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::MarkViewed {
                state: ViewedOverride::Viewed,
                ..
            } => "Marked viewed",
            Self::MarkViewed {
                state: ViewedOverride::Unviewed,
                ..
            } => "Marked unviewed",
            Self::MarkViewed { .. } => "Viewed mark cleared",
            Self::WatchLater { present: true, .. } => "Added to Watch Later",
            Self::WatchLater { .. } => "Removed from Watch Later",
            Self::Favorite { starred: true, .. } => "Starred",
            Self::Favorite { .. } => "Unstarred",
            Self::PinChannel { pinned: true, .. } => "Channel pinned",
            Self::PinChannel { .. } => "Channel unpinned",
            Self::Taste {
                polarity: TastePolarity::More,
                ..
            } => "More like this",
            Self::Taste {
                polarity: TastePolarity::Less,
                ..
            } => "Less like this",
            Self::Taste { .. } => "Taste signal cleared",
            Self::HideVideo { hidden: true, .. } => "Video hidden",
            Self::HideVideo { .. } => "Video shown",
            Self::MuteChannel { muted: true, .. } => "Channel hidden",
            Self::MuteChannel { .. } => "Channel shown",
            Self::HideKeyword { hidden: true, .. } => "Keyword hidden",
            Self::HideKeyword { .. } => "Keyword shown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriageError {
    /// The manager is read-only during a private session.
    PrivateSession,
    /// Bad video or channel id, or an empty keyword.
    Invalid,
}

/// The user state for one app session, with an undo stack.
#[derive(Debug, Clone)]
pub struct YoutubeManager {
    state: YoutubeUserState,
    undo: Vec<TriageAction>,
    private_session: bool,
    dirty: bool,
}

impl YoutubeManager {
    #[must_use]
    pub fn new(state: YoutubeUserState, private_session: bool) -> Self {
        Self {
            state,
            undo: Vec::new(),
            private_session,
            dirty: false,
        }
    }

    #[must_use]
    pub fn state(&self) -> &YoutubeUserState {
        &self.state
    }

    /// Edit the state outside triage (groups, channel settings, view prefs).
    /// Refused in a private session.
    pub fn edit(&mut self, edit: impl FnOnce(&mut YoutubeUserState)) -> Result<(), TriageError> {
        if self.private_session {
            return Err(TriageError::PrivateSession);
        }
        edit(&mut self.state);
        self.dirty = true;
        Ok(())
    }

    /// Entering a private session drops the undo stack.
    pub fn set_private_session(&mut self, private_session: bool) {
        if private_session {
            self.undo.clear();
        }
        self.private_session = private_session;
    }

    /// Whether there are changes not yet saved.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_saved(&mut self) {
        self.dirty = false;
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Apply a triage action. `Ok(false)` when it changed nothing.
    pub fn apply(&mut self, action: TriageAction, now: i64) -> Result<bool, TriageError> {
        if self.private_session {
            return Err(TriageError::PrivateSession);
        }
        let Some(inverse) = self.apply_inner(action, now)? else {
            return Ok(false);
        };
        self.undo.push(inverse);
        if self.undo.len() > MAX_UNDO {
            self.undo.remove(0);
        }
        self.dirty = true;
        Ok(true)
    }

    /// `Z`: undo the last triage action. Returns the action that restored the
    /// earlier state (its [`TriageAction::label`] is the toast).
    pub fn undo(&mut self, now: i64) -> Option<TriageAction> {
        if self.private_session {
            return None;
        }
        let inverse = self.undo.pop()?;
        match self.apply_inner(inverse.clone(), now) {
            Ok(_) => {
                self.dirty = true;
                Some(inverse)
            }
            Err(_) => None,
        }
    }

    /// Forget what was watched ([`YoutubeUserState::clear_watched`]), in a private
    /// session too. An undo does not bring a verdict back. The caller clears the
    /// files with [`YoutubeManagerStore::clear_watched`].
    pub fn clear_watched(&mut self, now: i64) {
        self.state.clear_watched(now);
        self.undo
            .retain(|action| !matches!(action, TriageAction::MarkViewed { .. }));
    }

    /// Record a playback observation. Refused in a private session.
    pub fn record_playback(
        &mut self,
        video_id: &str,
        channel_id: Option<&str>,
        position: f64,
        duration: f64,
        finished: bool,
        now: i64,
    ) -> bool {
        if self.private_session {
            return false;
        }
        let changed = self
            .state
            .record_watch(video_id, channel_id, position, duration, finished, now);
        self.dirty |= changed;
        changed
    }

    /// Fill watch metrics from history ([`YoutubeUserState::ingest_history`]).
    /// Refused in a private session.
    pub fn ingest_history(
        &mut self,
        history: &History,
        channel_of: impl Fn(&str) -> Option<String>,
    ) -> usize {
        if self.private_session {
            return 0;
        }
        let changed = self.state.ingest_history(history, channel_of);
        self.dirty |= changed > 0;
        changed
    }

    /// Apply and return the inverse, or `None` when nothing changed.
    fn apply_inner(
        &mut self,
        action: TriageAction,
        now: i64,
    ) -> Result<Option<TriageAction>, TriageError> {
        let state = &mut self.state;
        match action {
            TriageAction::MarkViewed {
                video_id,
                state: verdict,
            } => {
                if !is_video_id(&video_id) {
                    return Err(TriageError::Invalid);
                }
                let previous = state
                    .manual_viewed
                    .get(&video_id)
                    .map_or(ViewedOverride::Cleared, |mark| mark.state);
                if previous == verdict {
                    return Ok(None);
                }
                state.manual_viewed.insert(
                    video_id.clone(),
                    ViewedMark {
                        state: verdict,
                        updated_at_unix: now,
                    },
                );
                Ok(Some(TriageAction::MarkViewed {
                    video_id,
                    state: previous,
                }))
            }
            TriageAction::WatchLater {
                mut video,
                present,
                index,
            } => {
                if !is_video_id(&video.video_id) {
                    return Err(TriageError::Invalid);
                }
                // The list outlives the account, so its progress does not go in.
                video.yt_watched_percent = None;
                let current = state.watch_later_index(&video.video_id);
                if current.is_some() == present {
                    return Ok(None);
                }
                let snapshot = state
                    .watch_later
                    .iter()
                    .find(|e| e.video.video_id == video.video_id)
                    .map(|e| e.video.clone());
                state
                    .watch_later
                    .retain(|e| e.video.video_id != video.video_id);
                let inverse_video = snapshot.unwrap_or_else(|| video.clone());
                let entry = WatchLaterEntry {
                    video,
                    added_at_unix: now,
                    removed: !present,
                    updated_at_unix: now,
                };
                if present {
                    let active: Vec<usize> = state
                        .watch_later
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| !e.removed)
                        .map(|(i, _)| i)
                        .collect();
                    let slot = index
                        .and_then(|i| active.get(i).copied())
                        .unwrap_or(state.watch_later.len());
                    state.watch_later.insert(slot, entry);
                } else {
                    state.watch_later.push(entry);
                }
                Ok(Some(TriageAction::WatchLater {
                    video: inverse_video,
                    present: !present,
                    index: current,
                }))
            }
            TriageAction::Favorite { mut video, starred } => {
                if !is_video_id(&video.video_id) {
                    return Err(TriageError::Invalid);
                }
                video.yt_watched_percent = None;
                let previous = state.favorite_videos.get(&video.video_id).cloned();
                if previous.as_ref().is_some_and(|m| m.starred) == starred {
                    return Ok(None);
                }
                let inverse_video = previous
                    .as_ref()
                    .and_then(|m| m.video.clone())
                    .unwrap_or_else(|| video.clone());
                state.favorite_videos.insert(
                    video.video_id.clone(),
                    FavoriteMark {
                        starred,
                        video: Some(video),
                        updated_at_unix: now,
                    },
                );
                Ok(Some(TriageAction::Favorite {
                    video: inverse_video,
                    starred: !starred,
                }))
            }
            TriageAction::PinChannel {
                channel_id,
                name,
                pinned,
            } => {
                let previous = state
                    .channel(&channel_id)
                    .is_some_and(|p| p.pinned_favorite);
                if previous == pinned {
                    return Ok(None);
                }
                if !state.edit_channel(&channel_id, &name, now, |prefs| {
                    prefs.pinned_favorite = pinned
                }) {
                    return Err(TriageError::Invalid);
                }
                Ok(Some(TriageAction::PinChannel {
                    channel_id,
                    name,
                    pinned: previous,
                }))
            }
            TriageAction::Taste {
                target,
                polarity,
                channel_id,
                keywords,
            } => {
                let target = match target {
                    TasteTarget::Keyword(word) => {
                        let word = normalize_keyword(&word);
                        if word.is_empty() {
                            return Err(TriageError::Invalid);
                        }
                        TasteTarget::Keyword(word)
                    }
                    TasteTarget::Video(ref id) if !is_video_id(id) => {
                        return Err(TriageError::Invalid);
                    }
                    TasteTarget::Channel(ref id) if !is_channel_id(id) => {
                        return Err(TriageError::Invalid);
                    }
                    other => other,
                };
                let previous = state.taste(&target).cloned();
                let previous_polarity = previous
                    .as_ref()
                    .map_or(TastePolarity::Neutral, |s| s.polarity);
                if previous_polarity == polarity {
                    return Ok(None);
                }
                let signal = TasteSignal {
                    target: target.clone(),
                    polarity,
                    channel_id: channel_id.filter(|id| is_channel_id(id)),
                    keywords: keywords
                        .iter()
                        .map(|k| normalize_keyword(k))
                        .filter(|k| !k.is_empty())
                        .take(8)
                        .collect(),
                    updated_at_unix: now,
                };
                let inverse = TriageAction::Taste {
                    target: target.clone(),
                    polarity: previous_polarity,
                    channel_id: previous
                        .as_ref()
                        .map_or(signal.channel_id.clone(), |s| s.channel_id.clone()),
                    keywords: previous
                        .as_ref()
                        .map_or(signal.keywords.clone(), |s| s.keywords.clone()),
                };
                match state.taste_signals.iter_mut().find(|s| s.target == target) {
                    Some(slot) => *slot = signal,
                    None => state.taste_signals.push(signal),
                }
                Ok(Some(inverse))
            }
            TriageAction::HideVideo { video_id, hidden } => {
                if !is_video_id(&video_id) {
                    return Err(TriageError::Invalid);
                }
                let previous = state.hidden_videos.get(&video_id).is_some_and(|m| m.hidden);
                if previous == hidden {
                    return Ok(None);
                }
                state.hidden_videos.insert(
                    video_id.clone(),
                    KeywordMark {
                        hidden,
                        updated_at_unix: now,
                    },
                );
                Ok(Some(TriageAction::HideVideo {
                    video_id,
                    hidden: previous,
                }))
            }
            TriageAction::MuteChannel {
                channel_id,
                name,
                muted,
            } => {
                let previous = state.is_muted(&channel_id);
                if previous == muted {
                    return Ok(None);
                }
                if !state.edit_channel(&channel_id, &name, now, |p| p.muted = muted) {
                    return Err(TriageError::Invalid);
                }
                Ok(Some(TriageAction::MuteChannel {
                    channel_id,
                    name,
                    muted: previous,
                }))
            }
            TriageAction::HideKeyword { keyword, hidden } => {
                let keyword = normalize_keyword(&keyword);
                if keyword.is_empty() || keyword.chars().count() > MAX_TEXT_CHARS {
                    return Err(TriageError::Invalid);
                }
                let previous = state
                    .hidden_keywords
                    .get(&keyword)
                    .is_some_and(|m| m.hidden);
                if previous == hidden {
                    return Ok(None);
                }
                state.hidden_keywords.insert(
                    keyword.clone(),
                    KeywordMark {
                        hidden,
                        updated_at_unix: now,
                    },
                );
                Ok(Some(TriageAction::HideKeyword {
                    keyword,
                    hidden: previous,
                }))
            }
        }
    }
}

// ---- ephemeral feed cache ------------------------------------------------

/// Which fetched list a cached page belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FeedKey {
    Subscriptions,
    Channel(String),
    Search(String),
}

impl FeedKey {
    /// A search key with the query normalized like saved topics.
    #[must_use]
    pub fn search(query: &str) -> Self {
        Self::Search(normalize_keyword(query))
    }

    #[must_use]
    pub fn as_key(&self) -> String {
        match self {
            Self::Subscriptions => "subscriptions".to_owned(),
            Self::Channel(id) => format!("channel:{id}"),
            Self::Search(query) => format!("search:{query}"),
        }
    }

    #[must_use]
    pub fn parse(key: &str) -> Option<Self> {
        if key == "subscriptions" {
            return Some(Self::Subscriptions);
        }
        if let Some(id) = key.strip_prefix("channel:") {
            return is_channel_id(id).then(|| Self::Channel(id.to_owned()));
        }
        key.strip_prefix("search:")
            .filter(|q| !q.is_empty())
            .map(|q| Self::Search(q.to_owned()))
    }

    /// Seconds a cached page stays fresh.
    #[must_use]
    pub fn ttl_secs(&self) -> i64 {
        match self {
            Self::Subscriptions => 10 * 60,
            Self::Channel(_) | Self::Search(_) => 30 * 60,
        }
    }
}

/// Seconds the subscribed-channels list stays fresh.
pub const CHANNELS_TTL_SECS: i64 = 6 * 60 * 60;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CachedFeed {
    pub fetched_at_unix: i64,
    pub videos: Vec<FeedVideo>,
    pub continuation: Option<String>,
}

const UNKNOWN_CHANNEL_NOTE: &str = "These are the subscriptions of the personal channel of your Google account. OK Player could not find out whether you use another channel.";

/// Last fetched pages, kept apart from the user state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedCache {
    pub version: u32,
    pub feeds: BTreeMap<String, CachedFeed>,
    pub channels: Vec<FeedChannel>,
    pub channels_fetched_at_unix: Option<i64>,
    /// Whose the subscriptions and the channels are ([`Self::claim`]). Empty
    /// while there are none.
    #[serde(skip_serializing_if = "String::is_empty")]
    owner: String,
    /// The subscribed-channels list while its pages still come in.
    #[serde(skip)]
    incoming_channels: Vec<FeedChannel>,
}

impl Default for FeedCache {
    fn default() -> Self {
        Self {
            version: FEED_CACHE_VERSION,
            feeds: BTreeMap::new(),
            channels: Vec::new(),
            channels_fetched_at_unix: None,
            owner: String::new(),
            incoming_channels: Vec::new(),
        }
    }
}

impl FeedCache {
    fn parse(text: &str) -> Option<Self> {
        serde_json::from_str::<Self>(text)
            .ok()
            .filter(|cache| cache.version == FEED_CACHE_VERSION)
    }

    /// Everything of the account from now on is of `owner`: the name of its
    /// channel's lists ([`crate::youtube_channel::AccountChannel::lists`]), or
    /// [`UNKNOWN_CHANNEL`]. What another one read goes first. Call it before a
    /// list of the account is stored. `true` when something had to go.
    pub fn claim(&mut self, owner: &str) -> bool {
        if self.owner == owner {
            return false;
        }
        let another = !self.owner.is_empty();
        self.drop_account_lists();
        owner.clone_into(&mut self.owner);
        another
    }

    /// Whose the lists of the account are, empty when there are none.
    #[must_use]
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// What to say about lists that were read while nobody knew the channel.
    #[must_use]
    pub fn account_note(&self) -> Option<&'static str> {
        (self.owner.ends_with(UNKNOWN_CHANNEL) && self.feed(&FeedKey::Subscriptions).is_some())
            .then_some(UNKNOWN_CHANNEL_NOTE)
    }

    /// Earlier versions did not write down whose the lists are, and read all of
    /// them as the personal channel. They read channel pages with the account
    /// too, so those have its progress in the cards.
    fn drop_unowned(&mut self) {
        if self.owner.is_empty() {
            self.drop_account_lists();
        }
    }

    /// Everything that was read as the account goes. Searches and the pages of
    /// channels are read without it and stay.
    pub fn drop_account_lists(&mut self) {
        self.feeds.remove(&FeedKey::Subscriptions.as_key());
        self.channels.clear();
        self.channels_fetched_at_unix = None;
        self.incoming_channels.clear();
        self.forget_progress();
        self.owner.clear();
    }

    /// Store a fetched page. A first page replaces the feed; a continuation
    /// page appends the cards not seen yet.
    pub fn store_page(&mut self, key: &FeedKey, page: &BrowsePage, first_page: bool, now: i64) {
        let feed = self.feeds.entry(key.as_key()).or_default();
        if first_page {
            feed.videos.clear();
        }
        // A continuation for a feed that is not cached (pruned, or never
        // stored) starts it: with no time it would be pruned at once.
        if first_page || feed.fetched_at_unix == 0 {
            feed.fetched_at_unix = now;
        }
        let mut seen: HashSet<String> = feed.videos.iter().map(|v| v.video_id.clone()).collect();
        for video in &page.videos {
            if feed.videos.len() >= MAX_VIDEOS_PER_FEED {
                break;
            }
            if seen.insert(video.video_id.clone()) {
                feed.videos.push(video.clone());
            }
        }
        feed.continuation.clone_from(&page.continuation);
        self.prune(now);
    }

    /// Store a page of the subscribed-channels list. The list and its time change
    /// with the last page only: a read that breaks off leaves the earlier list, and
    /// the next visit reads again.
    pub fn store_channels(&mut self, page: &BrowsePage, first_page: bool, now: i64) {
        if first_page {
            self.incoming_channels.clear();
        }
        for channel in &page.channels {
            if !self
                .incoming_channels
                .iter()
                .any(|c| c.channel_id == channel.channel_id)
            {
                self.incoming_channels.push(channel.clone());
            }
        }
        if page.continuation.is_none() {
            self.channels = std::mem::take(&mut self.incoming_channels);
            self.channels_fetched_at_unix = Some(now);
        }
    }

    /// Drop the account's own progress from the cards. `false` when none had any.
    pub fn forget_progress(&mut self) -> bool {
        let mut had = false;
        for video in self.feeds.values_mut().flat_map(|feed| &mut feed.videos) {
            had |= video.yt_watched_percent.take().is_some();
        }
        had
    }

    #[must_use]
    pub fn feed(&self, key: &FeedKey) -> Option<&CachedFeed> {
        self.feeds.get(&key.as_key())
    }

    #[must_use]
    pub fn is_fresh(&self, key: &FeedKey, now: i64) -> bool {
        self.feed(key)
            .is_some_and(|feed| now.saturating_sub(feed.fetched_at_unix) < key.ttl_secs())
    }

    #[must_use]
    pub fn channels_fresh(&self, now: i64) -> bool {
        self.channels_fetched_at_unix
            .is_some_and(|at| now.saturating_sub(at) < CHANNELS_TTL_SECS)
    }

    /// Every cached card with its feed key.
    pub fn entries(&self) -> impl Iterator<Item = (FeedKey, &FeedVideo)> {
        self.timed_entries().map(|(key, _, video)| (key, video))
    }

    /// Every cached card with its feed key and that feed's fetch time.
    pub fn timed_entries(&self) -> impl Iterator<Item = (FeedKey, i64, &FeedVideo)> {
        self.feeds
            .iter()
            .filter_map(|(key, feed)| FeedKey::parse(key).map(|key| (key, feed)))
            .flat_map(|(key, feed)| {
                feed.videos
                    .iter()
                    .map(move |video| (key.clone(), feed.fetched_at_unix, video))
            })
    }

    /// The freshest cached card for a video id, with its feed's fetch time.
    #[must_use]
    pub fn find_timed_video(&self, video_id: &str) -> Option<(i64, &FeedVideo)> {
        self.feeds
            .values()
            .filter_map(|feed| {
                feed.videos
                    .iter()
                    .find(|v| v.video_id == video_id)
                    .map(|v| (feed.fetched_at_unix, v))
            })
            .max_by_key(|(at, _)| *at)
    }

    /// Whether the cached subscribed-channels list holds this channel.
    #[must_use]
    pub fn is_subscribed_channel(&self, channel_id: &str) -> bool {
        self.channels.iter().any(|c| c.channel_id == channel_id)
    }

    /// The freshest cached card for a video id.
    #[must_use]
    pub fn find_video(&self, video_id: &str) -> Option<&FeedVideo> {
        self.find_timed_video(video_id).map(|(_, video)| video)
    }

    /// Drop week-old feeds and keep at most 64, newest first.
    pub fn prune(&mut self, now: i64) {
        self.feeds
            .retain(|_, feed| now.saturating_sub(feed.fetched_at_unix) <= CACHE_MAX_AGE_SECS);
        if self.feeds.len() > MAX_CACHED_FEEDS {
            let mut ages: Vec<(i64, String)> = self
                .feeds
                .iter()
                .map(|(key, feed)| (feed.fetched_at_unix, key.clone()))
                .collect();
            ages.sort();
            let excess = self.feeds.len() - MAX_CACHED_FEEDS;
            for (_, key) in ages.into_iter().take(excess) {
                self.feeds.remove(&key);
            }
        }
    }
}

// ---- files ---------------------------------------------------------------

/// Whether a save reached the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreWrite {
    Written,
    /// Private session: nothing was written.
    SuppressedPrivateSession,
}

/// The two files of the YouTube manager in one directory.
#[derive(Debug, Clone)]
pub struct YoutubeManagerStore {
    dir: PathBuf,
}

impl YoutubeManagerStore {
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    #[must_use]
    pub fn user_state_path(&self) -> PathBuf {
        self.dir.join(USER_STATE_FILE)
    }

    #[must_use]
    pub fn feed_cache_path(&self) -> PathBuf {
        self.dir.join(FEED_CACHE_FILE)
    }

    /// The saved user state; the default state when there is no file yet.
    /// A damaged or newer-version file is an error, so it is never overwritten
    /// by accident.
    pub fn load_user_state(&self) -> io::Result<YoutubeUserState> {
        let Some(text) = read_optional(&self.user_state_path(), MAX_STATE_BYTES)? else {
            return Ok(YoutubeUserState::default());
        };
        let mut state = YoutubeUserState::default();
        import_state_json(&mut state, &text, ImportMode::Replace)
            .map_err(|_| io::Error::from(ErrorKind::InvalidData))?;
        Ok(state)
    }

    pub fn save_user_state(
        &self,
        state: &YoutubeUserState,
        private_session: bool,
    ) -> io::Result<StoreWrite> {
        if private_session {
            return Ok(StoreWrite::SuppressedPrivateSession);
        }
        write_atomic(
            &self.dir,
            &self.user_state_path(),
            export_state_json(state).as_bytes(),
        )?;
        Ok(StoreWrite::Written)
    }

    /// Whether the saved user state still has progress of the account, as earlier
    /// versions wrote it. Loading drops it; the file keeps it until the next save.
    #[must_use]
    pub fn holds_account_progress(&self) -> bool {
        read_optional(&self.user_state_path(), MAX_STATE_BYTES)
            .ok()
            .flatten()
            .is_some_and(|text| text.contains("\"yt_watched_percent\""))
    }

    /// Forget what was watched in both files: the user state
    /// ([`YoutubeUserState::clear_watched`]) and the progress in the cached cards.
    /// A state file that cannot be read is an error and stays as it is. A cache
    /// that cannot be read may hold progress all the same, and an empty one takes
    /// its place: it is only a cache.
    pub fn clear_watched(&self, now: i64) -> io::Result<()> {
        let state = self.load_user_state().and_then(|mut state| {
            if state.clear_watched(now) {
                self.save_user_state(&state, false)?;
            }
            Ok(())
        });
        let cleared = match read_optional(&self.feed_cache_path(), MAX_CACHE_BYTES) {
            Ok(None) => None,
            Ok(Some(text)) => match FeedCache::parse(&text) {
                Some(mut cache) => cache.forget_progress().then(|| {
                    cache.drop_unowned();
                    cache
                }),
                None => Some(FeedCache::default()),
            },
            Err(_) => Some(FeedCache::default()),
        };
        if let Some(cache) = cleared {
            self.save_feed_cache(&cache, false)?;
        }
        state
    }

    /// The cached feeds; empty when the file is missing, damaged or of another
    /// version (it is only a cache).
    #[must_use]
    pub fn load_feed_cache(&self) -> FeedCache {
        read_optional(&self.feed_cache_path(), MAX_CACHE_BYTES)
            .ok()
            .flatten()
            .and_then(|text| FeedCache::parse(&text))
            .map(|mut cache| {
                cache.drop_unowned();
                cache
            })
            .unwrap_or_default()
    }

    pub fn save_feed_cache(
        &self,
        cache: &FeedCache,
        private_session: bool,
    ) -> io::Result<StoreWrite> {
        if private_session {
            return Ok(StoreWrite::SuppressedPrivateSession);
        }
        let bytes =
            serde_json::to_vec(cache).map_err(|_| io::Error::from(ErrorKind::InvalidData))?;
        if bytes.len() > MAX_CACHE_BYTES {
            return Err(ErrorKind::InvalidInput.into());
        }
        write_atomic(&self.dir, &self.feed_cache_path(), &bytes)?;
        Ok(StoreWrite::Written)
    }
}

fn read_optional(path: &Path, max_bytes: usize) -> io::Result<Option<String>> {
    match fs::metadata(path) {
        Ok(meta) if meta.len() > max_bytes as u64 => Err(ErrorKind::InvalidData.into()),
        Ok(_) => fs::read_to_string(path).map(Some),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn write_atomic(dir: &Path, target: &Path, bytes: &[u8]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let mut staged = tempfile::Builder::new()
        .prefix(".youtube-manager-")
        .suffix(".tmp")
        .tempfile_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(staged.path(), fs::Permissions::from_mode(0o600))?;
    }
    staged.write_all(bytes)?;
    staged.flush()?;
    staged.as_file().sync_all()?;
    staged.persist(target).map_err(|err| err.error)?;
    Ok(())
}

#[cfg(test)]
#[path = "youtube_manager_tests.rs"]
mod tests;
