use super::*;

use crate::youtube_browse::BrowsePage;
use crate::youtube_manager::{
    FavoriteMark, GROUP_DEEP_DIVES, GROUP_NEWS, GROUP_TECH, KeywordMark, TasteSignal, ViewedMark,
};

const NOW: i64 = 1_766_000_000;
const CH_A: &str = "UC_x5XG1OV2P6uZZ5FSM9Ttw";
const CH_B: &str = "UCBR8-60-B28hp2BmDPdntcQ";
const CH_C: &str = "UCcccccccccccccccccccccc";
const CH_D: &str = "UCdddddddddddddddddddddd";

fn ctx(local_hour: u8) -> RankContext {
    RankContext {
        now_unix: NOW,
        local_hour,
    }
}

fn card(
    id: &str,
    title: &str,
    channel: &str,
    duration: Option<u32>,
    age_hours: Option<i64>,
) -> FeedVideo {
    FeedVideo {
        video_id: id.to_owned(),
        title: title.to_owned(),
        channel_id: Some(channel.to_owned()),
        channel_name: Some(format!("Channel {}", &channel[2..4])),
        duration_seconds: duration,
        published_unix_estimate: age_hours.map(|h| NOW - h * 3_600),
        ..FeedVideo::default()
    }
}

fn cache_with(key: FeedKey, videos: Vec<FeedVideo>, cache: &mut FeedCache) {
    cache.store_page(
        &key,
        &BrowsePage {
            videos,
            ..BrowsePage::default()
        },
        true,
        NOW,
    );
}

fn subscriptions(videos: Vec<FeedVideo>) -> FeedCache {
    let mut cache = FeedCache::default();
    cache_with(FeedKey::Subscriptions, videos, &mut cache);
    cache
}

fn query(feed: FeedKind) -> FeedQuery {
    FeedQuery::new(feed, &ViewPrefs::default())
}

fn ids(items: &[RankedVideo]) -> Vec<&str> {
    items.iter().map(|r| r.item.video_id.as_str()).collect()
}

fn run(q: &FeedQuery, cache: &FeedCache, state: &YoutubeUserState, hour: u8) -> FeedResult {
    run_query(q, cache, state, ctx(hour), RankerHooks::default())
}

fn find<'a>(items: &'a [RankedVideo], id: &str) -> &'a RankedVideo {
    items.iter().find(|r| r.item.video_id == id).unwrap()
}

#[test]
fn channel_completion_boosts_and_early_abandon_penalises_a_channel() {
    let mut state = YoutubeUserState::default();
    for (i, id) in [
        "vidAdone001",
        "vidAdone002",
        "vidAdone003",
        "vidAdone004",
        "vidAdone005",
    ]
    .iter()
    .enumerate()
    {
        state.record_watch(
            id,
            Some(CH_A),
            600.0,
            600.0,
            true,
            NOW - 86_400 * (i as i64 + 1),
        );
    }
    for id in ["vidBquit001", "vidBquit002", "vidBquit003"] {
        state.record_watch(id, Some(CH_B), 30.0, 600.0, false, NOW - 86_400);
    }
    let cache = subscriptions(vec![
        card("vidBnew0001", "B upload", CH_B, Some(1200), Some(48)),
        card("vidCnew0001", "C upload", CH_C, Some(1200), Some(48)),
        card("vidAnew0001", "A upload", CH_A, Some(1200), Some(48)),
    ]);
    let result = run(&query(FeedKind::ForMe), &cache, &state, 14);
    assert_eq!(
        ids(&result.items),
        ["vidAnew0001", "vidCnew0001", "vidBnew0001"]
    );
    let a = find(&result.items, "vidAnew0001");
    assert_eq!(a.score, 70);
    assert!(a.reasons.contains(&RankReason::ChannelCompletion {
        completed: 5,
        watched: 5,
        points: 15
    }));
    assert_eq!(a.label(), "For Me 70 · Watched 5/5 · New");
    let b = find(&result.items, "vidBnew0001");
    assert_eq!(b.score, 40);
    assert!(b.reasons.contains(&RankReason::ChannelAbandon {
        abandoned: 3,
        watched: 3,
        points: -15
    }));
    assert_eq!(find(&result.items, "vidCnew0001").score, 55);
}

#[test]
fn time_of_day_moves_quick_news_up_in_the_morning_and_deep_dives_in_the_evening() {
    let mut state = YoutubeUserState::default();
    state.edit_channel(CH_B, "News Desk", NOW, |p| {
        p.group_ids = vec![GROUP_NEWS.to_owned()]
    });
    state.edit_channel(CH_C, "Long Form", NOW, |p| {
        p.group_ids = vec![GROUP_DEEP_DIVES.to_owned()]
    });
    let cache = subscriptions(vec![
        card(
            "vidDeep0001",
            "Three hour history",
            CH_C,
            Some(45 * 60),
            Some(48),
        ),
        card("vidNews0001", "Headlines", CH_B, Some(8 * 60), Some(48)),
    ]);
    let q = query(FeedKind::ForMe);

    let morning = run(&q, &cache, &state, 8);
    assert_eq!(ids(&morning.items), ["vidNews0001", "vidDeep0001"]);
    let news = find(&morning.items, "vidNews0001");
    assert_eq!(news.score, 74);
    assert!(news.reasons.contains(&RankReason::TimeOfDayFit {
        part: DayPart::Morning,
        label: "Morning Quick".to_owned(),
        points: 13
    }));
    assert_eq!(find(&morning.items, "vidDeep0001").score, 61);

    let evening = run(&q, &cache, &state, 21);
    assert_eq!(ids(&evening.items), ["vidDeep0001", "vidNews0001"]);
    let deep = find(&evening.items, "vidDeep0001");
    assert_eq!(deep.score, 74);
    assert_eq!(deep.label(), "For Me 74 · Evening Deep Dive · Deep Dives ↑");

    // Afternoon: no window fits, both tie and feed order stays.
    let afternoon = run(&q, &cache, &state, 14);
    assert_eq!(ids(&afternoon.items), ["vidDeep0001", "vidNews0001"]);
    assert_eq!(afternoon.items[0].score, afternoon.items[1].score);
}

#[test]
fn a_hidden_word_counts_with_either_spelling_wherever_it_is_in_the_title() {
    for word in ["зелёный", "зеленый"] {
        let mut state = YoutubeUserState::default();
        let mark = KeywordMark {
            hidden: true,
            updated_at_unix: NOW,
        };
        state.hidden_keywords.insert(word.to_owned(), mark);
        let videos = vec![
            card("vidGreen001", "ЗЕЛЕНЫЙ чай", CH_C, Some(600), Some(1)),
            card("vidGreen002", "Про «Зелёный» чай", CH_C, Some(600), Some(1)),
            card("vidBlack001", "Чёрный чай", CH_C, Some(600), Some(1)),
        ];
        let mut cache = subscriptions(videos.clone());
        let found = "чай".to_owned();
        cache_with(FeedKey::search(&found), videos.clone(), &mut cache);
        cache_with(FeedKey::Channel(CH_C.to_owned()), videos, &mut cache);
        for feed in [
            FeedKind::ForMe,
            FeedKind::AllSubscriptions,
            FeedKind::Search(found.clone()),
            FeedKind::Channel(CH_C.to_owned()),
        ] {
            let result = run(&query(feed.clone()), &cache, &state, 12);
            assert_eq!(ids(&result.items), ["vidBlack001"], "{word} {feed:?}");
        }
    }
}

#[test]
fn taste_signals_hidden_keywords_and_muted_channels_shape_for_me() {
    let mut state = YoutubeUserState::default();
    let signal = |target, polarity| TasteSignal {
        target,
        polarity,
        channel_id: None,
        keywords: Vec::new(),
        updated_at_unix: NOW,
    };
    state.taste_signals.push(signal(
        TasteTarget::Keyword("proxmox".to_owned()),
        TastePolarity::More,
    ));
    state.taste_signals.push(signal(
        TasteTarget::Channel(CH_B.to_owned()),
        TastePolarity::Less,
    ));
    state.taste_signals.push(signal(
        TasteTarget::Keyword("withdrawn".to_owned()),
        TastePolarity::Neutral,
    ));
    state.hidden_keywords.insert(
        "reaction".to_owned(),
        KeywordMark {
            hidden: true,
            updated_at_unix: NOW,
        },
    );
    state.edit_channel(CH_D, "Noisy", NOW, |p| p.muted = true);
    let cache = subscriptions(vec![
        card(
            "vidPlain001",
            "Garden tour withdrawn",
            CH_C,
            Some(1200),
            Some(48),
        ),
        card(
            "vidProxmox1",
            "Proxmox cluster upgrade",
            CH_C,
            Some(1200),
            Some(48),
        ),
        card(
            "vidReact001",
            "Celebrity Reaction compilation",
            CH_C,
            Some(1200),
            Some(48),
        ),
        card("vidMuted001", "Anything", CH_D, Some(1200), Some(48)),
        card("vidLessCh01", "Less channel", CH_B, Some(1200), Some(48)),
    ]);
    let result = run(&query(FeedKind::ForMe), &cache, &state, 14);
    assert_eq!(
        ids(&result.items),
        ["vidProxmox1", "vidPlain001", "vidLessCh01"]
    );
    assert_eq!(result.hidden.keyword, 1);
    assert_eq!(result.hidden.muted, 1);
    let proxmox = find(&result.items, "vidProxmox1");
    assert_eq!(proxmox.score, 63);
    assert!(
        proxmox.label().contains("More like “proxmox”"),
        "{}",
        proxmox.label()
    );
    assert_eq!(find(&result.items, "vidPlain001").score, 55);
    assert_eq!(find(&result.items, "vidLessCh01").score, 35);

    // A video signal moves the rated video and its channel's other uploads.
    let mut state = YoutubeUserState::default();
    state.taste_signals.push(TasteSignal {
        target: TasteTarget::Video("vidRated001".to_owned()),
        polarity: TastePolarity::Less,
        channel_id: Some(CH_A.to_owned()),
        keywords: vec!["kernel".to_owned(), "scheduler".to_owned()],
        updated_at_unix: NOW,
    });
    let rated = card(
        "vidRated001",
        "Kernel scheduler",
        CH_A,
        Some(1200),
        Some(48),
    );
    let sibling = card(
        "vidSibling1",
        "Kernel scheduler part two",
        CH_A,
        Some(1200),
        Some(48),
    );
    assert_eq!(score_video(&rated, &state, ctx(14)).score, 15);
    assert_eq!(score_video(&sibling, &state, ctx(14)).score, 42);
}

#[test]
fn status_filters_merge_manual_local_and_youtube_progress() {
    let mut state = YoutubeUserState::default();
    let mark = |state: &mut YoutubeUserState, id: &str, verdict| {
        state.manual_viewed.insert(
            id.to_owned(),
            ViewedMark {
                state: verdict,
                updated_at_unix: NOW,
            },
        );
    };
    mark(&mut state, "vidManual01", ViewedOverride::Viewed);
    mark(&mut state, "vidUnview01", ViewedOverride::Unviewed);
    mark(&mut state, "vidCleared1", ViewedOverride::Cleared);
    state.record_watch("vidLocal001", Some(CH_A), 600.0, 600.0, true, NOW);
    state.record_watch("vidLocalHf1", Some(CH_A), 300.0, 600.0, false, NOW);
    let with_yt = |id: &str, percent| FeedVideo {
        yt_watched_percent: Some(percent),
        ..card(id, id, CH_C, Some(1200), Some(48))
    };
    let cache = subscriptions(vec![
        card("vidManual01", "m", CH_C, Some(1200), Some(48)),
        card("vidLocal001", "l", CH_C, Some(1200), Some(48)),
        with_yt("vidYtDone01", 95),
        with_yt("vidUnview01", 100),
        with_yt("vidYtHalf01", 40),
        card("vidLocalHf1", "h", CH_C, Some(1200), Some(48)),
        with_yt("vidCleared1", 92),
        card("vidFresh001", "f", CH_C, Some(1200), Some(48)),
    ]);
    let mut q = query(FeedKind::AllSubscriptions);
    q.sort = SortMode::Newest;
    let pick = |status| {
        let mut q = q.clone();
        q.status = status;
        let mut found: Vec<String> = run(&q, &cache, &state, 14)
            .items
            .into_iter()
            .map(|r| r.item.video_id)
            .collect();
        found.sort();
        found
    };
    assert_eq!(
        pick(StatusFilter::Unwatched),
        ["vidFresh001", "vidLocalHf1", "vidUnview01", "vidYtHalf01"]
    );
    assert_eq!(
        pick(StatusFilter::InProgress),
        ["vidLocalHf1", "vidYtHalf01"]
    );
    assert_eq!(
        pick(StatusFilter::Viewed),
        ["vidCleared1", "vidLocal001", "vidManual01", "vidYtDone01"]
    );
    assert_eq!(pick(StatusFilter::All).len(), 8);
    let half = card("vidLocalHf1", "h", CH_C, None, None);
    assert_eq!(
        watch_status(&half, &state),
        WatchStatus::InProgress { percent: 50 }
    );
}

#[test]
fn noise_filters_hide_shorts_split_live_and_bucket_durations() {
    let state = YoutubeUserState::default();
    let short = FeedVideo {
        is_short: true,
        ..card("vidShort001", "short", CH_A, Some(40), Some(1))
    };
    let live = FeedVideo {
        is_live: true,
        ..card("vidLive0001", "live", CH_A, None, Some(1))
    };
    let premiere = FeedVideo {
        is_upcoming_premiere: true,
        ..card("vidPremier1", "premiere", CH_A, None, None)
    };
    let cache = subscriptions(vec![
        short.clone(),
        live,
        premiere,
        card("vidQuick001", "quick", CH_A, Some(5 * 60), Some(1)),
        card("vidStand001", "standard", CH_A, Some(20 * 60), Some(1)),
        card("vidDeep0001", "deep", CH_A, Some(45 * 60), Some(1)),
        card("vidNoLen001", "unknown length", CH_A, None, Some(1)),
    ]);
    let base = query(FeedKind::AllSubscriptions);
    let default = run(&base, &cache, &state, 14);
    assert_eq!(default.hidden.shorts, 1);
    assert_eq!(ids(&default.live), ["vidLive0001", "vidPremier1"]);
    assert_eq!(default.items.len(), 4);

    let mut q = base.clone();
    q.hide_shorts = false;
    q.live_mode = LiveMode::Inline;
    let everything = run(&q, &cache, &state, 14);
    assert_eq!(everything.items.len(), 7);
    assert!(everything.live.is_empty());

    q.live_mode = LiveMode::Hide;
    let hidden = run(&q, &cache, &state, 14);
    assert_eq!(hidden.hidden.live, 2);
    assert_eq!(hidden.items.len(), 5);

    let bucket = |duration| {
        let mut q = base.clone();
        q.duration = duration;
        let mut found = ids(&run(&q, &cache, &state, 14).items)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        found.sort();
        found
    };
    assert_eq!(bucket(DurationFilter::QuickUnder10m), ["vidQuick001"]);
    assert_eq!(bucket(DurationFilter::Standard10To30m), ["vidStand001"]);
    assert_eq!(bucket(DurationFilter::DeepDiveOver30m), ["vidDeep0001"]);

    // Watch Later is curated by hand: noise filters do not apply there.
    let mut state = YoutubeUserState::default();
    state
        .watch_later
        .push(crate::youtube_manager::WatchLaterEntry {
            video: short,
            added_at_unix: NOW,
            removed: false,
            updated_at_unix: NOW,
        });
    let later = run(&query(FeedKind::WatchLater), &cache, &state, 14);
    assert_eq!(ids(&later.items), ["vidShort001"]);
}

#[test]
fn sorts_order_by_date_duration_and_last_viewed_with_unknowns_last() {
    let mut state = YoutubeUserState::default();
    state.record_watch("vidN4000001", None, 30.0, 60.0, false, NOW - 10);
    state.record_watch("vidN1000001", None, 100.0, 300.0, false, NOW - 100);
    let cache = subscriptions(vec![
        card("vidN1000001", "n1", CH_A, Some(300), Some(1)),
        card("vidN2000001", "n2", CH_A, None, Some(10)),
        card("vidN3000001", "n3", CH_A, Some(1200), None),
        card("vidN4000001", "n4", CH_A, Some(60), Some(100)),
    ]);
    let sorted = |sort| {
        let mut q = query(FeedKind::AllSubscriptions);
        q.status = StatusFilter::All;
        q.sort = sort;
        ids(&run(&q, &cache, &state, 14).items)
            .into_iter()
            .map(|id| id[3..5].to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(sorted(SortMode::Newest), ["N1", "N2", "N4", "N3"]);
    assert_eq!(sorted(SortMode::Oldest), ["N4", "N2", "N1", "N3"]);
    assert_eq!(sorted(SortMode::DurationAsc), ["N4", "N1", "N3", "N2"]);
    assert_eq!(sorted(SortMode::DurationDesc), ["N3", "N1", "N4", "N2"]);
    assert_eq!(sorted(SortMode::Viewed), ["N4", "N1", "N2", "N3"]);
}

#[test]
fn saved_topics_feed_for_me_and_their_group_and_unknown_channel_pages_stay_out() {
    let mut state = YoutubeUserState::default();
    let topic = state
        .add_saved_topic("Proxmox ZFS", Some(GROUP_TECH), NOW)
        .unwrap();
    state.edit_channel(CH_A, "Dev", NOW, |p| {
        p.group_ids = vec![GROUP_NEWS.to_owned()]
    });
    let mut cache = FeedCache::default();
    cache_with(
        FeedKey::Subscriptions,
        vec![card(
            "vidSubs0001",
            "Weekly roundup",
            CH_A,
            Some(1200),
            Some(48),
        )],
        &mut cache,
    );
    cache_with(
        FeedKey::search("proxmox zfs"),
        vec![card(
            "vidTopic001",
            "Homelab build",
            CH_C,
            Some(1200),
            Some(48),
        )],
        &mut cache,
    );
    cache_with(
        FeedKey::Channel(CH_A.to_owned()),
        vec![card(
            "vidChanA001",
            "Older upload",
            CH_A,
            Some(1200),
            Some(48),
        )],
        &mut cache,
    );
    cache_with(
        FeedKey::Channel(CH_D.to_owned()),
        vec![card("vidChanD001", "Unrelated", CH_D, Some(1200), Some(48))],
        &mut cache,
    );
    cache_with(
        FeedKey::search("one-off search"),
        vec![card("vidOneOff01", "One-off", CH_C, Some(1200), Some(48))],
        &mut cache,
    );

    let mut for_me = ids(&run(&query(FeedKind::ForMe), &cache, &state, 14).items)
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    for_me.sort();
    assert_eq!(for_me, ["vidChanA001", "vidSubs0001", "vidTopic001"]);
    let result = run(&query(FeedKind::ForMe), &cache, &state, 14);
    let topic_card = find(&result.items, "vidTopic001");
    assert!(topic_card.reasons.contains(&RankReason::TopicMatch {
        topic: "proxmox zfs".to_owned(),
        points: 8
    }));
    assert!(topic_card.reasons.contains(&RankReason::GroupBoost {
        group: "Tech".to_owned(),
        points: 6
    }));
    assert_eq!(topic_card.score, 69);

    let tech = run(
        &query(FeedKind::Group(GROUP_TECH.to_owned())),
        &cache,
        &state,
        14,
    );
    assert_eq!(ids(&tech.items), ["vidTopic001"]);
    let mut news = ids(&run(
        &query(FeedKind::Group(GROUP_NEWS.to_owned())),
        &cache,
        &state,
        14,
    )
    .items)
    .into_iter()
    .map(str::to_owned)
    .collect::<Vec<_>>();
    news.sort();
    assert_eq!(news, ["vidChanA001", "vidSubs0001"]);
    let channel = run(
        &query(FeedKind::Channel(CH_D.to_owned())),
        &cache,
        &state,
        14,
    );
    assert_eq!(ids(&channel.items), ["vidChanD001"]);
    let search = run(
        &query(FeedKind::Search("  ONE-OFF   search".to_owned())),
        &cache,
        &state,
        14,
    );
    assert_eq!(ids(&search.items), ["vidOneOff01"]);
    assert!(state.remove_saved_topic(&topic, NOW));
    let for_me = run(&query(FeedKind::ForMe), &cache, &state, 14);
    assert!(
        for_me
            .items
            .iter()
            .all(|r| r.item.video_id != "vidTopic001")
    );
}

#[test]
fn pinned_tier_and_in_progress_boost_and_favorites_feed_lists_stars_and_pins() {
    let mut state = YoutubeUserState::default();
    state.edit_channel(CH_A, "Dev", NOW, |p| {
        p.pinned_favorite = true;
        p.tier_boost = 2;
    });
    let progress = FeedVideo {
        yt_watched_percent: Some(40),
        ..card("vidHalf0001", "Half watched", CH_C, Some(1200), Some(400))
    };
    let pinned = card("vidPinned01", "Pinned upload", CH_A, Some(1200), Some(400));
    let starred = card(
        "vidStarred1",
        "Starred elsewhere",
        CH_D,
        Some(1200),
        Some(400),
    );
    state.favorite_videos.insert(
        starred.video_id.clone(),
        FavoriteMark {
            starred: true,
            video: Some(starred.clone()),
            updated_at_unix: NOW,
        },
    );
    let cache = subscriptions(vec![progress.clone(), pinned.clone()]);
    let pinned_ranked = score_video(&pinned, &state, ctx(14));
    assert_eq!(pinned_ranked.score, 80);
    assert_eq!(pinned_ranked.label(), "For Me 80 · ★ Channel · Tier ↑");
    let progress_ranked = score_video(&progress, &state, ctx(14));
    assert_eq!(progress_ranked.score, 62);
    assert!(progress_ranked.reasons.contains(&RankReason::InProgress {
        percent: 40,
        points: 12
    }));

    let favorites = run(&query(FeedKind::Favorites), &cache, &state, 14);
    assert_eq!(ids(&favorites.items).len(), 2);
    assert!(ids(&favorites.items).contains(&"vidStarred1"));
    assert!(ids(&favorites.items).contains(&"vidPinned01"));
}

struct BoostTitle {
    word: &'static str,
}

impl SemanticScorer for BoostTitle {
    fn adjust(&self, video: &FeedVideo, interests: &[InterestTopic]) -> Option<SemanticAdjustment> {
        video.title.contains(self.word).then(|| SemanticAdjustment {
            delta: 30 + 10 * interests.len() as i32,
            label: "Similar to starred".to_owned(),
        })
    }
}

struct StorageInterest;

impl InterestProfileSource for StorageInterest {
    fn interest_topics(&self) -> Vec<InterestTopic> {
        vec![InterestTopic {
            label: "Storage".to_owned(),
            keywords: vec!["ZFS".to_owned()],
            weight: 1.0,
        }]
    }
}

#[test]
fn semantic_scorer_and_interest_profile_hooks_change_ranking_with_reasons() {
    let state = YoutubeUserState::default();
    let cache = subscriptions(vec![
        card("vidGarden01", "Garden tour", CH_C, Some(1200), Some(2)),
        card("vidZfsPool1", "ZFS pool tuning", CH_C, Some(1200), Some(48)),
    ]);
    let q = query(FeedKind::ForMe);

    let baseline = run(&q, &cache, &state, 14);
    assert_eq!(ids(&baseline.items), ["vidGarden01", "vidZfsPool1"]);
    let explicit_noop = run_query(
        &q,
        &cache,
        &state,
        ctx(14),
        RankerHooks {
            semantic: &NoopSemanticScorer,
            interests: &EmptyInterestProfile,
        },
    );
    assert_eq!(explicit_noop, baseline);

    let with_interest = run_query(
        &q,
        &cache,
        &state,
        ctx(14),
        RankerHooks {
            semantic: &NoopSemanticScorer,
            interests: &StorageInterest,
        },
    );
    assert_eq!(ids(&with_interest.items), ["vidZfsPool1", "vidGarden01"]);
    let zfs = find(&with_interest.items, "vidZfsPool1");
    assert_eq!(zfs.score, 67);
    assert!(zfs.reasons.contains(&RankReason::Interest {
        topic: "Storage".to_owned(),
        points: 12
    }));

    let semantic = BoostTitle { word: "ZFS" };
    let with_semantic = run_query(
        &q,
        &cache,
        &state,
        ctx(14),
        RankerHooks {
            semantic: &semantic,
            interests: &EmptyInterestProfile,
        },
    );
    assert_eq!(ids(&with_semantic.items), ["vidZfsPool1", "vidGarden01"]);
    let zfs = find(&with_semantic.items, "vidZfsPool1");
    assert_eq!(zfs.score, 80, "the delta is clamped to 25");
    assert_eq!(zfs.label(), "For Me 80 · Similar to starred · New");
}

#[test]
fn rank_label_shows_score_and_two_strongest_boosts() {
    let ranked = RankedVideo {
        item: FeedVideo::default(),
        score: 94,
        reasons: vec![
            RankReason::ChannelCompletion {
                completed: 5,
                watched: 5,
                points: 15,
            },
            RankReason::Older {
                days: 40,
                points: -4,
            },
            RankReason::GroupBoost {
                group: "Tech".to_owned(),
                points: 6,
            },
            RankReason::Fresh {
                hours: 3,
                points: 10,
            },
        ],
        status: WatchStatus::Unwatched,
    };
    assert_eq!(ranked.label(), "For Me 94 · Watched 5/5 · Tech ↑");
    let penalties_only = RankedVideo {
        reasons: vec![RankReason::AlreadyViewed { points: -30 }],
        score: 20,
        ..ranked
    };
    assert_eq!(penalties_only.label(), "For Me 20 · Viewed");
}

fn cache_at(key: FeedKey, videos: Vec<FeedVideo>, at: i64, cache: &mut FeedCache) {
    cache.store_page(
        &key,
        &BrowsePage {
            videos,
            ..BrowsePage::default()
        },
        true,
        at,
    );
}

#[test]
fn a_fresh_subscriptions_card_wins_over_stale_channel_and_search_copies() {
    let mut state = YoutubeUserState::default();
    state.add_saved_topic("kernel news", None, NOW - 4 * 86_400);
    state.edit_channel(CH_A, "Dev", NOW, |p| p.tier_boost = 1);
    let stale = card("vidShared01", "Kernel news live", CH_A, None, Some(80));
    let stale = FeedVideo {
        is_live: true,
        ..stale
    };
    let fresh = FeedVideo {
        is_live: false,
        yt_watched_percent: Some(100),
        duration_seconds: Some(3_600),
        ..stale.clone()
    };
    let mut cache = FeedCache::default();
    // "channel:…" and "search:…" sort before "subscriptions".
    cache_at(
        FeedKey::Channel(CH_A.to_owned()),
        vec![stale.clone()],
        NOW - 3 * 86_400,
        &mut cache,
    );
    cache_at(
        FeedKey::search("kernel news"),
        vec![stale.clone()],
        NOW - 2 * 86_400,
        &mut cache,
    );
    cache_at(FeedKey::Subscriptions, vec![fresh.clone()], NOW, &mut cache);

    let all = FeedQuery {
        status: StatusFilter::All,
        live_mode: LiveMode::Inline,
        ..query(FeedKind::ForMe)
    };
    let result = run(&all, &cache, &state, 14);
    assert_eq!(ids(&result.items), ["vidShared01"]);
    let shown = &result.items[0];
    assert_eq!(shown.item, fresh, "the newest fetch is the card shown");
    assert_eq!(shown.status, WatchStatus::Viewed);
    assert!(
        shown
            .reasons
            .iter()
            .any(|r| matches!(r, RankReason::TopicMatch { .. })),
        "the stale search copy still names its topic"
    );

    let unwatched = run(&query(FeedKind::ForMe), &cache, &state, 14);
    assert!(unwatched.items.is_empty() && unwatched.live.is_empty());
    assert_eq!(unwatched.hidden.status, 1);
    let channel = run(
        &FeedQuery {
            status: StatusFilter::All,
            ..query(FeedKind::Channel(CH_A.to_owned()))
        },
        &cache,
        &state,
        14,
    );
    assert_eq!(channel.items[0].item, fresh);
    assert!(
        channel.live.is_empty(),
        "an ended stream is not live any more"
    );
}

#[test]
fn a_demoted_card_label_shows_the_penalty_behind_a_small_boost() {
    let ranked = RankedVideo {
        item: FeedVideo::default(),
        score: 15,
        reasons: vec![
            RankReason::TasteMatch {
                label: "Less like this".to_owned(),
                points: -40,
            },
            RankReason::Fresh {
                hours: 30,
                points: 5,
            },
        ],
        status: WatchStatus::Unwatched,
    };
    assert_eq!(ranked.label(), "For Me 15 · Less like this · New");
    let viewed = RankedVideo {
        score: 25,
        reasons: vec![
            RankReason::AlreadyViewed { points: -30 },
            RankReason::Fresh {
                hours: 3,
                points: 5,
            },
        ],
        ..ranked.clone()
    };
    assert_eq!(viewed.label(), "For Me 25 · Viewed · New today");
    let boosted = RankedVideo {
        score: 55,
        ..viewed
    };
    assert_eq!(
        boosted.label(),
        "For Me 55 · New today",
        "at or above base: boosts"
    );
}

struct BlankLabel;

impl SemanticScorer for BlankLabel {
    fn adjust(
        &self,
        _video: &FeedVideo,
        _interests: &[InterestTopic],
    ) -> Option<SemanticAdjustment> {
        Some(SemanticAdjustment {
            delta: 20,
            label: "   ".to_owned(),
        })
    }
}

#[test]
fn a_blank_semantic_label_leaves_no_dangling_separator() {
    let state = YoutubeUserState::default();
    let cache = subscriptions(vec![card(
        "vidBlank001",
        "Anything",
        CH_C,
        Some(1200),
        None,
    )]);
    let result = run_query(
        &query(FeedKind::ForMe),
        &cache,
        &state,
        ctx(14),
        RankerHooks {
            semantic: &BlankLabel,
            interests: &EmptyInterestProfile,
        },
    );
    let label = result.items[0].label();
    assert_eq!(label, "For Me 70");
    assert!(!label.ends_with(' ') && !label.contains("·  "), "{label}");
}

fn keyword_signal(word: &str, polarity: TastePolarity) -> TasteSignal {
    TasteSignal {
        target: TasteTarget::Keyword(word.to_owned()),
        polarity,
        channel_id: None,
        keywords: Vec::new(),
        updated_at_unix: NOW,
    }
}

#[test]
fn keyword_taste_nets_opposite_signals_in_any_order() {
    let video = card("vidKeyword1", "zfs raid proxmox", CH_C, Some(1200), None);
    let less_first = YoutubeUserState {
        taste_signals: vec![
            keyword_signal("zfs", TastePolarity::Less),
            keyword_signal("raid", TastePolarity::Less),
            keyword_signal("proxmox", TastePolarity::More),
        ],
        ..YoutubeUserState::default()
    };
    let mut more_first = less_first.clone();
    more_first.taste_signals.rotate_right(1);
    let a = score_video(&video, &less_first, ctx(14));
    let b = score_video(&video, &more_first, ctx(14));
    // -12 -12 +8 = -16 both ways.
    assert_eq!(a.score, 34);
    assert_eq!(b.score, 34);

    let many_less = YoutubeUserState {
        taste_signals: ["zfs", "raid", "proxmox"]
            .iter()
            .map(|w| keyword_signal(w, TastePolarity::Less))
            .collect(),
        ..YoutubeUserState::default()
    };
    assert_eq!(
        score_video(&video, &many_less, ctx(14)).score,
        26,
        "capped at -24"
    );
}

#[test]
fn many_rated_videos_on_one_channel_add_one_capped_reason() {
    let mut state = YoutubeUserState::default();
    for i in 0..8 {
        state.taste_signals.push(TasteSignal {
            target: TasteTarget::Video(format!("vidRated00{i}")),
            polarity: TastePolarity::More,
            channel_id: Some(CH_A.to_owned()),
            keywords: vec!["kernel".to_owned(), "scheduler".to_owned()],
            updated_at_unix: NOW,
        });
    }
    state.taste_signals.push(TasteSignal {
        target: TasteTarget::Video("vidDisliked".to_owned()),
        polarity: TastePolarity::Less,
        channel_id: Some(CH_A.to_owned()),
        keywords: Vec::new(),
        updated_at_unix: NOW,
    });
    let upload = card(
        "vidNewUpld1",
        "Kernel scheduler deep dive",
        CH_A,
        Some(1200),
        None,
    );
    let ranked = score_video(&upload, &state, ctx(14));
    let taste: Vec<&RankReason> = ranked
        .reasons
        .iter()
        .filter(|r| matches!(r, RankReason::TasteMatch { .. }))
        .collect();
    assert_eq!(
        taste,
        [
            &RankReason::TasteMatch {
                label: "More like a rated video".to_owned(),
                points: 18,
            },
            &RankReason::TasteMatch {
                label: "Less like a rated video".to_owned(),
                points: -8,
            },
        ]
    );
    assert_eq!(ranked.score, 60);
    assert_eq!(
        ranked.label(),
        "For Me 60 · More like a rated video",
        "one label, not one per rating"
    );
}

#[test]
fn an_undone_pin_on_an_unsubscribed_channel_keeps_its_uploads_out_of_for_me() {
    let mut manager =
        crate::youtube_manager::YoutubeManager::new(YoutubeUserState::default(), false);
    let pin = crate::youtube_manager::TriageAction::PinChannel {
        channel_id: CH_D.to_owned(),
        name: "Browsed".to_owned(),
        pinned: true,
    };
    manager.apply(pin, NOW).unwrap();
    manager.undo(NOW).unwrap();
    assert!(manager.state().channel(CH_D).is_some(), "the record stays");

    let mut cache = FeedCache::default();
    cache_with(
        FeedKey::Channel(CH_D.to_owned()),
        vec![card(
            "vidBrowsed1",
            "Browsed upload",
            CH_D,
            Some(1200),
            Some(4),
        )],
        &mut cache,
    );
    cache_with(
        FeedKey::Channel(CH_C.to_owned()),
        vec![card(
            "vidSubbed01",
            "Subscribed upload",
            CH_C,
            Some(1200),
            Some(4),
        )],
        &mut cache,
    );
    cache.store_channels(
        &BrowsePage {
            channels: vec![crate::youtube_browse::FeedChannel {
                channel_id: CH_C.to_owned(),
                name: "Subscribed".to_owned(),
                ..Default::default()
            }],
            ..BrowsePage::default()
        },
        true,
        NOW,
    );
    let for_me = run(&query(FeedKind::ForMe), &cache, manager.state(), 14);
    assert_eq!(ids(&for_me.items), ["vidSubbed01"]);
    // The channel's own page still lists it.
    let page = run(
        &query(FeedKind::Channel(CH_D.to_owned())),
        &cache,
        manager.state(),
        14,
    );
    assert_eq!(ids(&page.items), ["vidBrowsed1"]);
}

#[test]
fn a_star_without_a_stored_card_is_listed_from_the_cache() {
    let mut state = YoutubeUserState::default();
    state.favorite_videos.insert(
        "vidStarOnly".to_owned(),
        FavoriteMark {
            starred: true,
            video: None,
            updated_at_unix: NOW,
        },
    );
    state.favorite_videos.insert(
        "vidNotCache".to_owned(),
        FavoriteMark {
            starred: true,
            video: None,
            updated_at_unix: NOW,
        },
    );
    let cache = subscriptions(vec![card("vidStarOnly", "Starred", CH_C, Some(1200), None)]);
    let favorites = run(&query(FeedKind::Favorites), &cache, &state, 14);
    assert_eq!(ids(&favorites.items), ["vidStarOnly"]);
}
