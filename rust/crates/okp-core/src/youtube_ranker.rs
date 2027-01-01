//! `For Me`: a deterministic, explainable ranking of the YouTube manager's
//! cards, plus the query engine (feeds, status and noise filters, sorts) the
//! shells render.
//!
//! Every point a card gets comes with a [`RankReason`], so a shell can say
//! why a card is where it is (`For Me 94 · Watched 5/5 · Tech ↑`). Signals:
//! completion history per channel, explicit taste signals and hidden
//! keywords, pinned channels and group weights, saved topics, the time of
//! day, and freshness. Two traits leave room for v1.1 without changing the
//! scorer: [`SemanticScorer`] (a local language or embedding model) and
//! [`InterestProfileSource`] (topics from a notes vault). Both default to
//! no-ops.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::youtube_browse::{FeedVideo, YT_VIEWED_PERCENT};
use crate::youtube_manager::{
    ChannelPrefs, DayPart, FeedCache, FeedKey, TastePolarity, TasteTarget, TopicGroup, ViewPrefs,
    ViewedOverride, YoutubeUserState, normalize_keyword,
};

const BASE_SCORE: i32 = 50;
const QUICK_SECS: u32 = 10 * 60;
const DEEP_DIVE_SECS: u32 = 30 * 60;
const MAX_SEMANTIC_DELTA: i32 = 25;
const MAX_INTEREST_POINTS: i32 = 20;
const MAX_TASTE_KEYWORD_POINTS: i32 = 24;
/// Cap, per polarity, on what other rated videos add to a card.
const MAX_TASTE_VIDEO_POINTS: i32 = 18;
const MAX_GROUP_POINTS: i32 = 24;
/// Local progress below this is "not started".
pub(crate) const STARTED_RATIO: f64 = 0.02;
/// YouTube progress below this is "not started".
const STARTED_PERCENT: u8 = 2;

/// Which list the feed pane shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FeedKind {
    ForMe,
    AllSubscriptions,
    WatchLater,
    Favorites,
    Group(String),
    Channel(String),
    Search(String),
}

impl FeedKind {
    /// Lists the user curated by hand: noise filters do not apply.
    fn is_curated(&self) -> bool {
        matches!(self, Self::WatchLater | Self::Favorites)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusFilter {
    /// Not viewed (cards in progress included).
    #[default]
    Unwatched,
    InProgress,
    Viewed,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveMode {
    /// Live streams and premieres in their own strip.
    #[default]
    Separate,
    Hide,
    Inline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DurationFilter {
    #[default]
    Any,
    QuickUnder10m,
    Standard10To30m,
    DeepDiveOver30m,
}

impl DurationFilter {
    fn accepts(self, seconds: Option<u32>) -> bool {
        match (self, seconds) {
            (Self::Any, _) => true,
            (_, None) => false,
            (Self::QuickUnder10m, Some(s)) => s < QUICK_SECS,
            (Self::Standard10To30m, Some(s)) => (QUICK_SECS..=DEEP_DIVE_SECS).contains(&s),
            (Self::DeepDiveOver30m, Some(s)) => s > DEEP_DIVE_SECS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortMode {
    #[default]
    ForMe,
    Newest,
    Oldest,
    DurationAsc,
    DurationDesc,
    /// Most recently watched first.
    Viewed,
}

/// One feed request from the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedQuery {
    pub feed: FeedKind,
    pub status: StatusFilter,
    pub hide_shorts: bool,
    pub live_mode: LiveMode,
    pub duration: DurationFilter,
    pub sort: SortMode,
    /// Local filter over the current feed (title or channel name).
    pub text_filter: Option<String>,
    /// Videos that a service of the viewer's own keeps away, as a hidden word does.
    pub unwanted: BTreeSet<String>,
}

impl FeedQuery {
    /// A query for `feed` with the persisted defaults.
    #[must_use]
    pub fn new(feed: FeedKind, prefs: &ViewPrefs) -> Self {
        Self {
            feed,
            status: prefs.status_filter,
            hide_shorts: prefs.hide_shorts,
            live_mode: prefs.live_mode,
            duration: prefs.duration_filter,
            sort: prefs.sort_mode,
            text_filter: None,
            unwanted: BTreeSet::new(),
        }
    }
}

/// Time the ranking runs at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RankContext {
    pub now_unix: i64,
    /// Local wall-clock hour `0..=23`, supplied by the shell.
    pub local_hour: u8,
}

impl RankContext {
    #[must_use]
    pub fn day_part(&self) -> DayPart {
        DayPart::from_local_hour(self.local_hour)
    }
}

/// Merged watch status of a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchStatus {
    Unwatched,
    InProgress { percent: u8 },
    Viewed,
}

/// The status of a card: the user's verdict first, then OK Player's own
/// history, then YouTube's read-only progress (viewed at 90% or more).
#[must_use]
pub fn watch_status(video: &FeedVideo, state: &YoutubeUserState) -> WatchStatus {
    match state.viewed_override(&video.video_id) {
        Some(ViewedOverride::Viewed) => return WatchStatus::Viewed,
        Some(ViewedOverride::Unviewed) => return WatchStatus::Unwatched,
        _ => {}
    }
    let local = state.watch_metrics.get(&video.video_id);
    if local.is_some_and(|m| m.completed) {
        return WatchStatus::Viewed;
    }
    let yt = video.yt_watched_percent.unwrap_or(0);
    if yt >= YT_VIEWED_PERCENT {
        return WatchStatus::Viewed;
    }
    let local_percent = local
        .filter(|m| m.completion_ratio >= STARTED_RATIO)
        .map_or(0, |m| (m.completion_ratio * 100.0).round() as u8);
    let percent = local_percent.max(if yt >= STARTED_PERCENT { yt } else { 0 });
    if percent > 0 {
        WatchStatus::InProgress { percent }
    } else {
        WatchStatus::Unwatched
    }
}

/// One weighted topic of the user's interests (v1.1: from a notes vault).
#[derive(Debug, Clone, PartialEq)]
pub struct InterestTopic {
    pub label: String,
    /// Lower-case words or phrases; any match counts.
    pub keywords: Vec<String>,
    /// `0.0..=1.0`.
    pub weight: f32,
}

/// Source of the user's interest profile.
pub trait InterestProfileSource: Send + Sync {
    fn interest_topics(&self) -> Vec<InterestTopic>;
}

/// No interest profile.
#[derive(Debug, Clone, Copy, Default)]
pub struct EmptyInterestProfile;

impl InterestProfileSource for EmptyInterestProfile {
    fn interest_topics(&self) -> Vec<InterestTopic> {
        Vec::new()
    }
}

/// A semantic scorer's verdict on one card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticAdjustment {
    /// Clamped to `±25`.
    pub delta: i32,
    /// Short reason, for example `Similar to starred`.
    pub label: String,
}

/// Optional semantic scoring of a card (v1.1: local LLM or embeddings).
pub trait SemanticScorer: Send + Sync {
    fn adjust(&self, video: &FeedVideo, interests: &[InterestTopic]) -> Option<SemanticAdjustment>;
}

/// No semantic scoring.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopSemanticScorer;

impl SemanticScorer for NoopSemanticScorer {
    fn adjust(
        &self,
        _video: &FeedVideo,
        _interests: &[InterestTopic],
    ) -> Option<SemanticAdjustment> {
        None
    }
}

/// The pluggable parts of the ranking.
#[derive(Clone, Copy)]
pub struct RankerHooks<'a> {
    pub semantic: &'a dyn SemanticScorer,
    pub interests: &'a dyn InterestProfileSource,
}

impl Default for RankerHooks<'static> {
    fn default() -> Self {
        Self {
            semantic: &NoopSemanticScorer,
            interests: &EmptyInterestProfile,
        }
    }
}

/// One contribution to a card's score.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RankReason {
    /// The user finishes this channel's videos.
    ChannelCompletion {
        completed: u32,
        watched: u32,
        points: i32,
    },
    /// The user leaves this channel's videos early.
    ChannelAbandon {
        abandoned: u32,
        watched: u32,
        points: i32,
    },
    /// The user rewatched a video of this channel.
    Rewatch {
        points: i32,
    },
    FavoriteChannel {
        points: i32,
    },
    ChannelTier {
        tier: i8,
        points: i32,
    },
    GroupBoost {
        group: String,
        points: i32,
    },
    TopicMatch {
        topic: String,
        points: i32,
    },
    TimeOfDayFit {
        part: DayPart,
        label: String,
        points: i32,
    },
    InProgress {
        percent: u8,
        points: i32,
    },
    TasteMatch {
        label: String,
        points: i32,
    },
    Fresh {
        hours: i64,
        points: i32,
    },
    Older {
        days: i64,
        points: i32,
    },
    AlreadyViewed {
        points: i32,
    },
    Interest {
        topic: String,
        points: i32,
    },
    Semantic {
        label: String,
        points: i32,
    },
}

impl RankReason {
    #[must_use]
    pub fn points(&self) -> i32 {
        match self {
            Self::ChannelCompletion { points, .. }
            | Self::ChannelAbandon { points, .. }
            | Self::Rewatch { points }
            | Self::FavoriteChannel { points }
            | Self::ChannelTier { points, .. }
            | Self::GroupBoost { points, .. }
            | Self::TopicMatch { points, .. }
            | Self::TimeOfDayFit { points, .. }
            | Self::InProgress { points, .. }
            | Self::TasteMatch { points, .. }
            | Self::Fresh { points, .. }
            | Self::Older { points, .. }
            | Self::AlreadyViewed { points }
            | Self::Interest { points, .. }
            | Self::Semantic { points, .. } => *points,
        }
    }

    /// Compact label for the card.
    #[must_use]
    pub fn short_label(&self) -> String {
        let arrow = |points: i32| if points >= 0 { "↑" } else { "↓" };
        match self {
            Self::ChannelCompletion {
                completed, watched, ..
            } => format!("Watched {completed}/{watched}"),
            Self::ChannelAbandon {
                abandoned, watched, ..
            } => format!("Skipped {abandoned}/{watched}"),
            Self::Rewatch { .. } => "Rewatched".to_owned(),
            Self::FavoriteChannel { .. } => "★ Channel".to_owned(),
            Self::ChannelTier { points, .. } => format!("Tier {}", arrow(*points)),
            Self::GroupBoost { group, points } => format!("{group} {}", arrow(*points)),
            Self::TopicMatch { topic, .. } => format!("Topic: {topic}"),
            Self::TimeOfDayFit { label, .. } => label.clone(),
            Self::InProgress { percent, .. } => format!("In progress {percent}%"),
            Self::TasteMatch { label, .. } => label.clone(),
            Self::Fresh { hours, .. } if *hours < 24 => "New today".to_owned(),
            Self::Fresh { .. } => "New".to_owned(),
            Self::Older { days, .. } => format!("{days}d old"),
            Self::AlreadyViewed { .. } => "Viewed".to_owned(),
            Self::Interest { topic, .. } => format!("Interest: {topic}"),
            Self::Semantic { label, .. } => label.clone(),
        }
    }
}

/// A card with its score and the reasons for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankedVideo {
    pub item: FeedVideo,
    /// `0..=100`.
    pub score: i32,
    /// Largest contributions first.
    pub reasons: Vec<RankReason>,
    pub status: WatchStatus,
}

impl RankedVideo {
    /// `For Me 94 · Watched 5/5 · Tech ↑`: the score and the two strongest
    /// reasons. A card at or above the base score shows its boosts; a card
    /// pushed below it shows the strongest reasons whatever their sign, so a
    /// small boost never hides the penalty that demoted it.
    #[must_use]
    pub fn label(&self) -> String {
        let mut label = format!("For Me {}", self.score);
        let labelled = || {
            self.reasons
                .iter()
                .map(|reason| (reason.points(), reason.short_label()))
                .filter(|(_, text)| !text.trim().is_empty())
        };
        let shown: Vec<String> = if self.score < BASE_SCORE || !labelled().any(|(p, _)| p > 0) {
            labelled().take(2).map(|(_, text)| text).collect()
        } else {
            labelled()
                .filter(|(points, _)| *points > 0)
                .take(2)
                .map(|(_, text)| text)
                .collect()
        };
        for text in shown {
            label.push_str(" · ");
            label.push_str(text.trim());
        }
        label
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ChannelStats {
    watched: u32,
    completed: u32,
    abandoned: u32,
    rewatched: u32,
}

/// Scores cards against one user state at one moment.
pub struct Ranker<'a> {
    state: &'a YoutubeUserState,
    ctx: RankContext,
    semantic: &'a dyn SemanticScorer,
    interests: Vec<InterestTopic>,
    channel_stats: HashMap<String, ChannelStats>,
}

impl<'a> Ranker<'a> {
    #[must_use]
    pub fn new(state: &'a YoutubeUserState, ctx: RankContext, hooks: RankerHooks<'a>) -> Self {
        let mut channel_stats: HashMap<String, ChannelStats> = HashMap::new();
        for metrics in state.watch_metrics.values() {
            let Some(channel) = &metrics.channel_id else {
                continue;
            };
            let stats = channel_stats.entry(channel.clone()).or_default();
            stats.watched += 1;
            stats.completed += u32::from(metrics.completed);
            stats.abandoned += u32::from(metrics.early_abandon);
            stats.rewatched += u32::from(metrics.watch_count >= 2);
        }
        Self {
            state,
            ctx,
            semantic: hooks.semantic,
            interests: hooks.interests.interest_topics(),
            channel_stats,
        }
    }

    /// Score one card. `topic_ids` are the saved topics whose search returned it.
    #[must_use]
    pub fn score_video(&self, video: &FeedVideo, topic_ids: &[String]) -> RankedVideo {
        let mut reasons = Vec::new();
        let status = watch_status(video, self.state);
        let text = video.match_text();
        match status {
            WatchStatus::InProgress { percent } => reasons.push(RankReason::InProgress {
                percent,
                points: 12,
            }),
            WatchStatus::Viewed => reasons.push(RankReason::AlreadyViewed { points: -30 }),
            WatchStatus::Unwatched => {}
        }

        let channel_prefs = video
            .channel_id
            .as_deref()
            .and_then(|id| self.state.channel(id));
        if let Some(stats) = video
            .channel_id
            .as_deref()
            .and_then(|id| self.channel_stats.get(id))
        {
            let rate = f64::from(stats.completed) / f64::from(stats.watched.max(1));
            let abandon_rate = f64::from(stats.abandoned) / f64::from(stats.watched.max(1));
            if rate >= 0.85 {
                reasons.push(RankReason::ChannelCompletion {
                    completed: stats.completed,
                    watched: stats.watched,
                    points: if stats.watched >= 2 { 15 } else { 6 },
                });
            } else if abandon_rate >= 0.5 && stats.completed * 7 < stats.watched {
                reasons.push(RankReason::ChannelAbandon {
                    abandoned: stats.abandoned,
                    watched: stats.watched,
                    points: if stats.watched >= 2 { -15 } else { -6 },
                });
            }
            if stats.rewatched > 0 {
                reasons.push(RankReason::Rewatch { points: 8 });
            }
        }
        if let Some(prefs) = channel_prefs {
            if prefs.pinned_favorite {
                reasons.push(RankReason::FavoriteChannel { points: 20 });
            }
            if prefs.tier_boost != 0 {
                reasons.push(RankReason::ChannelTier {
                    tier: prefs.tier_boost,
                    points: i32::from(prefs.tier_boost) * 5,
                });
            }
        }

        // Groups: from the channel, and from saved topics linked to a group.
        let mut groups: Vec<&TopicGroup> = Vec::new();
        if let Some(prefs) = channel_prefs {
            for id in &prefs.group_ids {
                if let Some(group) = self.state.group(id) {
                    push_group(&mut groups, group);
                }
            }
        }
        for topic in self.state.active_saved_topics() {
            let returned = topic_ids.contains(&topic.id);
            let words: Vec<&str> = topic.query.split_whitespace().collect();
            let matched = !words.is_empty() && words.iter().all(|word| text.contains(word));
            if returned || matched {
                reasons.push(RankReason::TopicMatch {
                    topic: topic.query.clone(),
                    points: 8,
                });
                if let Some(group) = topic
                    .group_id
                    .as_deref()
                    .and_then(|id| self.state.group(id))
                {
                    push_group(&mut groups, group);
                }
            }
        }
        let mut group_points = 0;
        for group in &groups {
            let points = (i32::from(group.weight) * 2).clamp(
                -MAX_GROUP_POINTS - group_points,
                MAX_GROUP_POINTS - group_points,
            );
            if points != 0 {
                group_points += points;
                reasons.push(RankReason::GroupBoost {
                    group: group.name.clone(),
                    points,
                });
            }
        }

        self.taste_reasons(video, &text, &mut reasons);
        self.time_of_day_reason(video, &groups, &mut reasons);

        if let Some(published) = video.published_unix_estimate {
            let age = self.ctx.now_unix.saturating_sub(published).max(0);
            let hours = age / 3_600;
            let days = age / 86_400;
            let points = match hours {
                0..6 => 10,
                6..24 => 8,
                24..72 => 5,
                72..168 => 2,
                _ if days > 180 => -8,
                _ if days > 30 => -4,
                _ => 0,
            };
            if points >= 5 {
                reasons.push(RankReason::Fresh { hours, points });
            } else if points < 0 {
                reasons.push(RankReason::Older { days, points });
            }
        }

        let mut interest_points = 0;
        for topic in &self.interests {
            if interest_points >= MAX_INTEREST_POINTS {
                break;
            }
            let hit = topic
                .keywords
                .iter()
                .map(|k| normalize_keyword(k))
                .any(|k| !k.is_empty() && text.contains(&k));
            let points = (topic.weight.clamp(0.0, 1.0) * 12.0).round() as i32;
            if hit && points > 0 {
                let points = points.min(MAX_INTEREST_POINTS - interest_points);
                interest_points += points;
                reasons.push(RankReason::Interest {
                    topic: topic.label.clone(),
                    points,
                });
            }
        }
        if let Some(adjustment) = self.semantic.adjust(video, &self.interests) {
            let points = adjustment
                .delta
                .clamp(-MAX_SEMANTIC_DELTA, MAX_SEMANTIC_DELTA);
            if points != 0 {
                reasons.push(RankReason::Semantic {
                    label: adjustment.label.trim().to_owned(),
                    points,
                });
            }
        }

        let score =
            (BASE_SCORE + reasons.iter().map(RankReason::points).sum::<i32>()).clamp(0, 100);
        reasons.sort_by_key(|reason| std::cmp::Reverse(reason.points().abs()));
        RankedVideo {
            item: video.clone(),
            score,
            reasons,
            status,
        }
    }

    fn taste_reasons(&self, video: &FeedVideo, text: &str, reasons: &mut Vec<RankReason>) {
        let mut keyword_points: i32 = 0;
        // Other rated videos: one summed, capped reason per polarity, so ten
        // ratings on one channel do not saturate every later upload.
        let mut rated_more: i32 = 0;
        let mut rated_less: i32 = 0;
        for signal in self.state.active_taste_signals() {
            let more = signal.polarity == TastePolarity::More;
            let sign = |plus: i32, minus: i32| if more { plus } else { -minus };
            let verb = if more { "More like" } else { "Less like" };
            match &signal.target {
                TasteTarget::Video(id) if *id == video.video_id => {
                    reasons.push(RankReason::TasteMatch {
                        label: format!("{verb} this"),
                        points: sign(25, 40),
                    });
                }
                TasteTarget::Video(_) => {
                    let same_channel =
                        signal.channel_id.is_some() && signal.channel_id == video.channel_id;
                    let shared = signal
                        .keywords
                        .iter()
                        .filter(|k| text.contains(k.as_str()))
                        .count();
                    let points = if same_channel { sign(6, 8) } else { 0 }
                        + if shared >= 2 { sign(5, 5) } else { 0 };
                    if more {
                        rated_more += points;
                    } else {
                        rated_less += points;
                    }
                }
                TasteTarget::Channel(id) if video.channel_id.as_deref() == Some(id) => {
                    reasons.push(RankReason::TasteMatch {
                        label: format!("{verb} channel"),
                        points: sign(12, 20),
                    });
                }
                TasteTarget::Channel(_) => {}
                TasteTarget::Keyword(word) if text.contains(word.as_str()) => {
                    // Clamp the running total, not its magnitude, so opposite
                    // signals still offset each other in any order.
                    let points = sign(8, 12).clamp(
                        -MAX_TASTE_KEYWORD_POINTS - keyword_points,
                        MAX_TASTE_KEYWORD_POINTS - keyword_points,
                    );
                    if points != 0 {
                        keyword_points += points;
                        reasons.push(RankReason::TasteMatch {
                            label: format!("{verb} “{word}”"),
                            points,
                        });
                    }
                }
                TasteTarget::Keyword(_) => {}
            }
        }
        for (points, verb) in [
            (rated_more.min(MAX_TASTE_VIDEO_POINTS), "More like"),
            (rated_less.max(-MAX_TASTE_VIDEO_POINTS), "Less like"),
        ] {
            if points != 0 {
                reasons.push(RankReason::TasteMatch {
                    label: format!("{verb} a rated video"),
                    points,
                });
            }
        }
    }

    fn time_of_day_reason(
        &self,
        video: &FeedVideo,
        groups: &[&TopicGroup],
        reasons: &mut Vec<RankReason>,
    ) {
        let part = self.ctx.day_part();
        let group_fit = groups
            .iter()
            .find(|group| group.preferred_time == part && part != DayPart::Any);
        let duration_fit = match (part, video.duration_seconds) {
            (DayPart::Morning, Some(s)) if s < QUICK_SECS && !video.is_short => Some("Quick"),
            (DayPart::Evening, Some(s)) if s >= DEEP_DIVE_SECS => Some("Deep Dive"),
            _ => None,
        };
        let points =
            if group_fit.is_some() { 8 } else { 0 } + if duration_fit.is_some() { 5 } else { 0 };
        if points == 0 {
            return;
        }
        // "Morning Quick" / "Evening Deep Dive" when the length fits,
        // otherwise the fitting group: "Morning News".
        let detail = match (group_fit, duration_fit) {
            (_, Some(fit)) => fit.to_owned(),
            (Some(group), None) => group.name.clone(),
            (None, None) => String::new(),
        };
        reasons.push(RankReason::TimeOfDayFit {
            part,
            label: format!("{} {detail}", part.label()),
            points,
        });
    }
}

fn push_group<'g>(groups: &mut Vec<&'g TopicGroup>, group: &'g TopicGroup) {
    if !groups.iter().any(|g| g.id == group.id) {
        groups.push(group);
    }
}

/// Score one card with the default hooks.
#[must_use]
pub fn score_video(video: &FeedVideo, state: &YoutubeUserState, ctx: RankContext) -> RankedVideo {
    Ranker::new(state, ctx, RankerHooks::default()).score_video(video, &[])
}

/// How many cards each filter removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HiddenCounts {
    pub video: usize,
    pub muted: usize,
    pub keyword: usize,
    pub shorts: usize,
    pub live: usize,
    pub duration: usize,
    pub status: usize,
    pub text: usize,
}

/// What the feed pane shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FeedResult {
    pub items: Vec<RankedVideo>,
    /// Live streams and premieres when [`LiveMode::Separate`].
    pub live: Vec<RankedVideo>,
    pub hidden: HiddenCounts,
}

struct Candidate<'a> {
    video: &'a FeedVideo,
    /// Fetch time of the feed the card came from (`i64::MIN` for a card the
    /// user state holds).
    fetched_at: i64,
    topics: Vec<String>,
}

/// Add a card, or merge it into the one already collected: the card from the
/// most recently fetched feed wins, whatever order the feeds are visited in,
/// so an old saved-search page never shadows a fresh subscriptions page.
fn add_candidate<'a>(
    out: &mut Vec<Candidate<'a>>,
    index: &mut HashMap<&'a str, usize>,
    video: &'a FeedVideo,
    fetched_at: i64,
    topic: Option<&str>,
) {
    let slot = *index.entry(video.video_id.as_str()).or_insert_with(|| {
        out.push(Candidate {
            video,
            fetched_at,
            topics: Vec::new(),
        });
        out.len() - 1
    });
    if fetched_at > out[slot].fetched_at {
        out[slot].video = video;
        out[slot].fetched_at = fetched_at;
    }
    if let Some(topic) = topic
        && !out[slot].topics.iter().any(|t| t == topic)
    {
        out[slot].topics.push(topic.to_owned());
    }
}

fn collect_candidates<'a>(
    feed: &FeedKind,
    cache: &'a FeedCache,
    state: &'a YoutubeUserState,
) -> Vec<Candidate<'a>> {
    let mut out = Vec::new();
    let mut index = HashMap::new();
    let topic_by_query: HashMap<&str, &str> = state
        .active_saved_topics()
        .map(|t| (t.query.as_str(), t.id.as_str()))
        .collect();
    let in_group = |video: &FeedVideo, group: &str| {
        video
            .channel_id
            .as_deref()
            .and_then(|id| state.channel(id))
            .is_some_and(|prefs| prefs.group_ids.iter().any(|g| g == group))
    };
    // A card the user state holds, refreshed from the cache when it has one.
    let held = |video: &'a FeedVideo| {
        cache
            .find_timed_video(&video.video_id)
            .unwrap_or((i64::MIN, video))
    };
    match feed {
        FeedKind::WatchLater => {
            for video in state.watch_later_videos() {
                let (at, video) = held(video);
                add_candidate(&mut out, &mut index, video, at, None);
            }
        }
        FeedKind::Favorites => {
            let mut starred: Vec<(i64, i64, &FeedVideo)> = state
                .favorite_videos
                .iter()
                .filter(|(_, mark)| mark.starred)
                .filter_map(|(id, mark)| {
                    let (at, video) = match &mark.video {
                        Some(video) => held(video),
                        None => cache.find_timed_video(id)?,
                    };
                    Some((mark.updated_at_unix, at, video))
                })
                .collect();
            starred.sort_by_key(|(starred_at, _, _)| std::cmp::Reverse(*starred_at));
            for (_, at, video) in starred {
                add_candidate(&mut out, &mut index, video, at, None);
            }
            for (_, at, video) in cache.timed_entries() {
                let pinned = video
                    .channel_id
                    .as_deref()
                    .and_then(|id| state.channel(id))
                    .is_some_and(|p| p.pinned_favorite);
                if pinned {
                    add_candidate(&mut out, &mut index, video, at, None);
                }
            }
        }
        FeedKind::AllSubscriptions => {
            if let Some(feed) = cache.feed(&FeedKey::Subscriptions) {
                for video in &feed.videos {
                    add_candidate(&mut out, &mut index, video, feed.fetched_at_unix, None);
                }
            }
        }
        FeedKind::Search(query) => {
            if let Some(feed) = cache.feed(&FeedKey::search(query)) {
                for video in &feed.videos {
                    add_candidate(&mut out, &mut index, video, feed.fetched_at_unix, None);
                }
            }
        }
        FeedKind::Channel(channel_id) => {
            for (_, at, video) in cache.timed_entries() {
                if video.channel_id.as_deref() == Some(channel_id.as_str()) {
                    add_candidate(&mut out, &mut index, video, at, None);
                }
            }
        }
        FeedKind::ForMe | FeedKind::Group(_) => {
            let group = match feed {
                FeedKind::Group(id) => Some(id.as_str()),
                _ => None,
            };
            for (key, at, video) in cache.timed_entries() {
                let topic = match &key {
                    FeedKey::Search(query) => match topic_by_query.get(query.as_str()) {
                        Some(topic) => Some(*topic),
                        None => continue,
                    },
                    FeedKey::Subscriptions => None,
                    FeedKey::Channel(id) => {
                        // A channel page joins For Me only for a channel the
                        // user follows: subscribed, or kept by their own
                        // settings. Browsing a channel, or pinning it and
                        // undoing that, leaves its uploads out.
                        let followed = cache.is_subscribed_channel(id)
                            || state.channel(id).is_some_and(ChannelPrefs::is_followed);
                        if !followed {
                            continue;
                        }
                        None
                    }
                };
                let belongs = match group {
                    None => true,
                    Some(group) => {
                        in_group(video, group)
                            || topic.is_some_and(|topic_id| {
                                state.active_saved_topics().any(|t| {
                                    t.id == topic_id && t.group_id.as_deref() == Some(group)
                                })
                            })
                    }
                };
                if belongs {
                    add_candidate(&mut out, &mut index, video, at, topic);
                }
            }
        }
    }
    out
}

fn status_matches(filter: StatusFilter, status: WatchStatus) -> bool {
    match filter {
        StatusFilter::All => true,
        StatusFilter::Unwatched => status != WatchStatus::Viewed,
        StatusFilter::InProgress => matches!(status, WatchStatus::InProgress { .. }),
        StatusFilter::Viewed => status == WatchStatus::Viewed,
    }
}

/// Run a feed query over the cache and the user state.
#[must_use]
pub fn run_query(
    query: &FeedQuery,
    cache: &FeedCache,
    state: &YoutubeUserState,
    ctx: RankContext,
    hooks: RankerHooks<'_>,
) -> FeedResult {
    let ranker = Ranker::new(state, ctx, hooks);
    let curated = query.feed.is_curated();
    let hidden_words = state.hidden_words();
    let text_filter = query
        .text_filter
        .as_deref()
        .map(normalize_keyword)
        .filter(|t| !t.is_empty());
    let mut result = FeedResult::default();
    let mut seen = HashSet::new();
    for candidate in collect_candidates(&query.feed, cache, state) {
        let video = candidate.video;
        if !seen.insert(video.video_id.as_str()) {
            continue;
        }
        let text = video.match_text();
        if !curated {
            if state
                .hidden_videos
                .get(&video.video_id)
                .is_some_and(|m| m.hidden)
                || query.unwanted.contains(&video.video_id)
            {
                result.hidden.video += 1;
                continue;
            }
            if video
                .channel_id
                .as_deref()
                .is_some_and(|id| state.is_muted(id))
            {
                result.hidden.muted += 1;
                continue;
            }
            if hidden_words.hide(&text) {
                result.hidden.keyword += 1;
                continue;
            }
            if query.hide_shorts && video.is_short {
                result.hidden.shorts += 1;
                continue;
            }
            if query.live_mode == LiveMode::Hide && (video.is_live || video.is_upcoming_premiere) {
                result.hidden.live += 1;
                continue;
            }
            if !query.duration.accepts(video.duration_seconds) {
                result.hidden.duration += 1;
                continue;
            }
        }
        if let Some(filter) = &text_filter {
            let channel = video.channel_name.as_deref().unwrap_or("").to_lowercase();
            if !text.contains(filter.as_str()) && !channel.contains(filter.as_str()) {
                result.hidden.text += 1;
                continue;
            }
        }
        let ranked = ranker.score_video(video, &candidate.topics);
        if !status_matches(query.status, ranked.status) {
            result.hidden.status += 1;
            continue;
        }
        if !curated
            && query.live_mode == LiveMode::Separate
            && (video.is_live || video.is_upcoming_premiere)
        {
            result.live.push(ranked);
        } else {
            result.items.push(ranked);
        }
    }
    sort_ranked(&mut result.items, query.sort, state);
    sort_ranked(&mut result.live, query.sort, state);
    result
}

fn sort_ranked(items: &mut [RankedVideo], sort: SortMode, state: &YoutubeUserState) {
    let published = |r: &RankedVideo| r.item.published_unix_estimate;
    let duration = |r: &RankedVideo| r.item.duration_seconds;
    // Unknown values sort last in every direction; ties keep feed order.
    match sort {
        SortMode::ForMe => items.sort_by(|a, b| {
            b.score.cmp(&a.score).then_with(|| {
                published(b)
                    .unwrap_or(i64::MIN)
                    .cmp(&published(a).unwrap_or(i64::MIN))
            })
        }),
        SortMode::Newest => {
            items.sort_by_key(|r| std::cmp::Reverse(published(r).unwrap_or(i64::MIN)))
        }
        SortMode::Oldest => items.sort_by_key(|r| published(r).unwrap_or(i64::MAX)),
        SortMode::DurationAsc => items.sort_by_key(|r| duration(r).unwrap_or(u32::MAX)),
        SortMode::DurationDesc => {
            items.sort_by_key(|r| std::cmp::Reverse(duration(r).map_or(-1, i64::from)))
        }
        SortMode::Viewed => {
            let watched_at = |r: &RankedVideo| {
                let local = state
                    .watch_metrics
                    .get(&r.item.video_id)
                    .map(|m| m.last_watched_at_unix);
                let manual = state
                    .manual_viewed
                    .get(&r.item.video_id)
                    .filter(|m| m.state == ViewedOverride::Viewed)
                    .map(|m| m.updated_at_unix);
                local.max(manual).unwrap_or(i64::MIN)
            };
            items.sort_by_key(|r| std::cmp::Reverse(watched_at(r)));
        }
    }
}

#[cfg(test)]
#[path = "youtube_ranker_tests.rs"]
mod tests;
