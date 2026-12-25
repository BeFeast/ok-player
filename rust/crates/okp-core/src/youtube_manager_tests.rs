use super::*;

use crate::history::FileEntry;
use crate::youtube_ranker::{DurationFilter, LiveMode, SortMode, StatusFilter};

const CH_A: &str = "UC_x5XG1OV2P6uZZ5FSM9Ttw";
const CH_B: &str = "UCBR8-60-B28hp2BmDPdntcQ";
const NOW: i64 = 1_766_000_000;

fn video(id: &str, title: &str, channel: &str) -> FeedVideo {
    FeedVideo {
        video_id: id.to_owned(),
        title: title.to_owned(),
        channel_id: Some(channel.to_owned()),
        channel_name: Some("Channel".to_owned()),
        duration_seconds: Some(600),
        ..FeedVideo::default()
    }
}

fn rich_state() -> YoutubeUserState {
    let mut state = YoutubeUserState::default();
    let custom = state.add_group("Homelab", GroupColor::Danger, 7, DayPart::Afternoon, NOW);
    state.edit_channel(CH_A, "Dev Channel", NOW, |prefs| {
        prefs.pinned_favorite = true;
        prefs.group_ids = vec![GROUP_TECH.to_owned(), custom.clone()];
        prefs.tier_boost = 2;
    });
    state.add_custom_channel(CH_B, "News Desk", NOW);
    state.edit_channel(CH_B, "", NOW, |prefs| prefs.muted = true);
    state
        .add_saved_topic("  Proxmox   ZFS ", Some(&custom), NOW)
        .unwrap();
    let mut manager = YoutubeManager::new(state, false);
    let card = video("vidLegacy01", "Kernel scheduling deep dive", CH_A);
    manager
        .apply(
            TriageAction::WatchLater {
                video: card.clone(),
                present: true,
                index: None,
            },
            NOW,
        )
        .unwrap();
    manager
        .apply(
            TriageAction::Favorite {
                video: card.clone(),
                starred: true,
            },
            NOW,
        )
        .unwrap();
    manager
        .apply(
            TriageAction::MarkViewed {
                video_id: "vidLockup01".to_owned(),
                state: ViewedOverride::Viewed,
            },
            NOW,
        )
        .unwrap();
    manager
        .apply(
            TriageAction::taste_for_video(&card, TastePolarity::More),
            NOW,
        )
        .unwrap();
    manager
        .apply(
            TriageAction::HideKeyword {
                keyword: "Reaction".to_owned(),
                hidden: true,
            },
            NOW,
        )
        .unwrap();
    manager.record_playback("vidLegacy01", Some(CH_A), 590.0, 600.0, false, NOW);
    let mut state = manager.state().clone();
    state.set_view_prefs(
        ViewPrefs {
            view_mode: ViewMode::Grid,
            rail_visible: false,
            hide_shorts: false,
            live_mode: LiveMode::Inline,
            duration_filter: DurationFilter::DeepDiveOver30m,
            status_filter: StatusFilter::All,
            sort_mode: SortMode::Newest,
            updated_at_unix: 0,
        },
        NOW,
    );
    state
}

#[test]
fn defaults_ship_four_groups_and_calm_view_prefs() {
    let state = YoutubeUserState::default();
    let names: Vec<&str> = state.active_groups().map(|g| g.name.as_str()).collect();
    assert_eq!(names, ["News", "Tech", "Music", "Deep Dives"]);
    assert_eq!(
        state.group(GROUP_NEWS).unwrap().preferred_time,
        DayPart::Morning
    );
    assert_eq!(
        state.group(GROUP_DEEP_DIVES).unwrap().preferred_time,
        DayPart::Evening
    );
    assert!(state.view_prefs.hide_shorts);
    assert_eq!(state.view_prefs.status_filter, StatusFilter::Unwatched);
    assert_eq!(state.view_prefs.live_mode, LiveMode::Separate);
    assert_eq!(state.version, USER_STATE_VERSION);
}

#[test]
fn export_import_round_trip_preserves_every_record() {
    let state = rich_state();
    let json = export_state_json(&state);
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["version"], 1);
    assert_eq!(value["view_prefs"]["view_mode"], "grid");
    assert_eq!(value["taste_signals"][0]["target"]["kind"], "video");

    let mut restored = YoutubeUserState::default();
    let summary = import_state_json(&mut restored, &json, ImportMode::Replace).unwrap();
    assert_eq!(restored, state);
    assert_eq!(summary.channels, 2);
    assert_eq!(summary.watch_later, 1);
    assert!(restored.is_watch_later("vidLegacy01"));
    assert!(restored.is_favorite("vidLegacy01"));
    assert_eq!(
        restored.viewed_override("vidLockup01"),
        Some(ViewedOverride::Viewed)
    );
    assert_eq!(restored.hidden_keywords().collect::<Vec<_>>(), ["reaction"]);
    assert_eq!(
        restored.active_saved_topics().next().unwrap().query,
        "proxmox zfs"
    );
    let metrics = &restored.watch_metrics["vidLegacy01"];
    assert!(metrics.completed);
    assert_eq!(metrics.watch_count, 1);
}

#[test]
fn merge_takes_newer_records_and_honours_tombstones() {
    let local = rich_state();
    // Another device: unstarred the video later, hid nothing new, and starred
    // a different one earlier than the local change.
    let mut remote = local.clone();
    remote.favorite_videos.insert(
        "vidLegacy01".to_owned(),
        FavoriteMark {
            starred: false,
            video: None,
            updated_at_unix: NOW + 60,
        },
    );
    remote.favorite_videos.insert(
        "vidOther001".to_owned(),
        FavoriteMark {
            starred: true,
            video: Some(video("vidOther001", "Other", CH_A)),
            updated_at_unix: NOW - 60,
        },
    );
    remote.hidden_keywords.insert(
        "reaction".to_owned(),
        KeywordMark {
            hidden: false,
            updated_at_unix: NOW - 1,
        },
    );
    remote.watch_later.push(WatchLaterEntry {
        video: video("vidRemote01", "Remote later", CH_B),
        added_at_unix: NOW + 5,
        removed: false,
        updated_at_unix: NOW + 5,
    });
    remote.view_prefs.updated_at_unix = NOW - 100;
    remote.view_prefs.hide_shorts = true;

    let mut merged = local.clone();
    let summary =
        import_state_json(&mut merged, &export_state_json(&remote), ImportMode::Merge).unwrap();
    assert!(!merged.is_favorite("vidLegacy01"), "newer unstar wins");
    assert!(merged.is_favorite("vidOther001"), "new record is added");
    assert_eq!(
        merged.hidden_keywords().collect::<Vec<_>>(),
        ["reaction"],
        "older unhide loses"
    );
    let later: Vec<&str> = merged
        .watch_later_videos()
        .map(|v| v.video_id.as_str())
        .collect();
    assert_eq!(later, ["vidLegacy01", "vidRemote01"]);
    assert!(!merged.view_prefs.hide_shorts, "older view prefs lose");
    assert_eq!(summary.favorites, 2);
    assert_eq!(summary.hidden_keywords, 0);
    assert!(!summary.view_prefs);

    // Merging the same document again changes nothing.
    let again = merged.clone();
    let summary = merged.merge_from(again.clone());
    assert_eq!(summary, MergeSummary::default());
    assert_eq!(merged, again);
}

#[test]
fn a_backup_neither_clears_what_was_watched_nor_loses_it_to_a_clearing() {
    let watched = |id: &str, marked: &str| {
        let mut manager = YoutubeManager::new(YoutubeUserState::default(), false);
        assert!(manager.record_playback(id, Some(CH_A), 300.0, 600.0, false, NOW));
        let viewed = TriageAction::MarkViewed {
            video_id: marked.to_owned(),
            state: ViewedOverride::Viewed,
        };
        assert_eq!(manager.apply(viewed, NOW), Ok(true));
        manager.state().clone()
    };
    let records = |state: &YoutubeUserState| (state.watch_metrics.len(), state.manual_viewed.len());
    let here = watched("vidLocal001", "vidLocal002");
    assert_eq!(records(&here), (1, 1));
    let mut cleared = watched("vidOther001", "vidOther002");
    assert!(cleared.clear_watched(NOW + 60));

    // From another computer, where the history was cleared later.
    let mut state = here.clone();
    let backup = export_state_json(&cleared);
    import_state_json(&mut state, &backup, ImportMode::Merge).unwrap();
    assert_eq!(records(&state), records(&here));

    // The viewer's own, from before the history was cleared here.
    import_state_json(&mut cleared, &export_state_json(&here), ImportMode::Merge).unwrap();
    assert_eq!(records(&cleared), records(&here));
}

#[test]
fn import_rejects_other_versions_and_drops_invalid_records() {
    let mut state = YoutubeUserState::default();
    assert_eq!(
        import_state_json(&mut state, r#"{"version": 2}"#, ImportMode::Merge),
        Err(ImportError::UnsupportedVersion(2))
    );
    assert_eq!(
        import_state_json(&mut state, r#"{"groups": []}"#, ImportMode::Merge),
        Err(ImportError::UnsupportedVersion(0))
    );
    assert_eq!(
        import_state_json(&mut state, "{not json", ImportMode::Merge),
        Err(ImportError::InvalidJson)
    );
    let doc = serde_json::json!({
        "version": 1,
        "favorite_videos": {
            "bad": {"starred": true, "updated_at_unix": 1},
            "vidGood0001": {"starred": true, "updated_at_unix": 1}
        },
        "channels": {"not-a-channel": {"channel_id": "not-a-channel"}},
        "future_field": {"ignored": true}
    });
    let summary = import_state_json(&mut state, &doc.to_string(), ImportMode::Merge).unwrap();
    assert_eq!(summary.favorites, 1);
    assert_eq!(summary.channels, 0);
    assert!(state.is_favorite("vidGood0001"));
    assert!(!state.favorite_videos.contains_key("bad"));
}

#[test]
fn undo_restores_each_triage_action_in_reverse_order() {
    let mut manager = YoutubeManager::new(YoutubeUserState::default(), false);
    let first = video("vidFirst001", "First", CH_A);
    let second = video("vidSecond01", "Second", CH_A);
    let third = video("vidThird001", "Third", CH_A);
    for card in [&first, &second, &third] {
        manager
            .apply(
                TriageAction::WatchLater {
                    video: card.clone(),
                    present: true,
                    index: None,
                },
                NOW,
            )
            .unwrap();
    }
    // Remove the middle one, then undo: it comes back in its old place.
    manager
        .apply(
            TriageAction::WatchLater {
                video: second.clone(),
                present: false,
                index: None,
            },
            NOW + 1,
        )
        .unwrap();
    assert_eq!(
        manager
            .state()
            .watch_later_videos()
            .map(|v| v.video_id.as_str())
            .collect::<Vec<_>>(),
        ["vidFirst001", "vidThird001"]
    );
    let undone = manager.undo(NOW + 2).unwrap();
    assert_eq!(undone.label(), "Added to Watch Later");
    assert_eq!(
        manager
            .state()
            .watch_later_videos()
            .map(|v| v.video_id.as_str())
            .collect::<Vec<_>>(),
        ["vidFirst001", "vidSecond01", "vidThird001"]
    );

    manager
        .apply(
            TriageAction::MarkViewed {
                video_id: first.video_id.clone(),
                state: ViewedOverride::Viewed,
            },
            NOW + 3,
        )
        .unwrap();
    manager
        .apply(
            TriageAction::taste_for_video(&first, TastePolarity::Less),
            NOW + 4,
        )
        .unwrap();
    manager
        .apply(
            TriageAction::HideKeyword {
                keyword: "Drama".to_owned(),
                hidden: true,
            },
            NOW + 5,
        )
        .unwrap();
    manager
        .apply(
            TriageAction::PinChannel {
                channel_id: CH_A.to_owned(),
                name: "Dev".to_owned(),
                pinned: true,
            },
            NOW + 6,
        )
        .unwrap();
    // A repeated action is a no-op and does not grow the stack.
    assert_eq!(
        manager.apply(
            TriageAction::HideKeyword {
                keyword: "drama".to_owned(),
                hidden: true
            },
            NOW + 7
        ),
        Ok(false)
    );

    assert_eq!(manager.undo(NOW + 8).unwrap().label(), "Channel unpinned");
    assert!(!manager.state().channel(CH_A).unwrap().pinned_favorite);
    assert_eq!(manager.undo(NOW + 9).unwrap().label(), "Keyword shown");
    assert_eq!(manager.state().hidden_keywords().count(), 0);
    assert_eq!(
        manager.undo(NOW + 10).unwrap().label(),
        "Taste signal cleared"
    );
    assert_eq!(
        manager
            .state()
            .taste(&TasteTarget::Video(first.video_id.clone()))
            .unwrap()
            .polarity,
        TastePolarity::Neutral
    );
    assert_eq!(
        manager.undo(NOW + 11).unwrap().label(),
        "Viewed mark cleared"
    );
    assert_eq!(manager.state().viewed_override(&first.video_id), None);
    // Tombstones carry the undo time so a sync partner learns about it.
    assert_eq!(
        manager.state().manual_viewed[&first.video_id].updated_at_unix,
        NOW + 11
    );
    assert!(manager.undo(NOW + 12).is_some());
    assert!(manager.undo(NOW + 13).is_some());
    assert!(manager.undo(NOW + 14).is_some());
    assert!(manager.undo(NOW + 15).is_none());
    assert_eq!(manager.state().watch_later_videos().count(), 0);
}

#[test]
fn private_session_keeps_manager_and_files_read_only() {
    let dir = okp_test_fixtures::unique_temp_dir("okp-yt-manager-private");
    let store = YoutubeManagerStore::new(dir.path().join("youtube"));
    let mut manager = YoutubeManager::new(YoutubeUserState::default(), true);
    let card = video("vidPrivate1", "Private", CH_A);
    assert_eq!(
        manager.apply(
            TriageAction::Favorite {
                video: card.clone(),
                starred: true
            },
            NOW
        ),
        Err(TriageError::PrivateSession)
    );
    assert!(!manager.record_playback("vidPrivate1", Some(CH_A), 600.0, 600.0, true, NOW));
    let mut history = History::default();
    history.files.insert(
        "https://www.youtube.com/watch?v=vidPrivate1".to_owned(),
        FileEntry {
            position: 600.0,
            duration: 600.0,
            finished: true,
            updated_at_unix: NOW,
            ..FileEntry::default()
        },
    );
    assert_eq!(manager.ingest_history(&history, |_| None), 0);
    assert_eq!(
        manager.edit(|state| state.view_prefs.hide_shorts = false),
        Err(TriageError::PrivateSession)
    );
    assert_eq!(manager.state(), &YoutubeUserState::default());
    assert_eq!(
        store.save_user_state(manager.state(), true).unwrap(),
        StoreWrite::SuppressedPrivateSession
    );
    assert_eq!(
        store.save_feed_cache(&FeedCache::default(), true).unwrap(),
        StoreWrite::SuppressedPrivateSession
    );
    assert!(!store.user_state_path().exists());
    assert!(!store.feed_cache_path().exists());

    // Leaving the private session makes it writable again.
    manager.set_private_session(false);
    assert_eq!(
        manager.apply(
            TriageAction::Favorite {
                video: card,
                starred: true
            },
            NOW
        ),
        Ok(true)
    );
}

#[test]
fn store_writes_state_and_cache_to_separate_private_files() {
    let dir = okp_test_fixtures::unique_temp_dir("okp-yt-manager-store");
    let store = YoutubeManagerStore::new(dir.path().join("youtube"));
    assert_eq!(
        store.load_user_state().unwrap(),
        YoutubeUserState::default()
    );
    assert_eq!(store.load_feed_cache(), FeedCache::default());

    let state = rich_state();
    assert_eq!(
        store.save_user_state(&state, false).unwrap(),
        StoreWrite::Written
    );
    let mut cache = FeedCache::default();
    cache.claim("lists1");
    cache.store_page(
        &FeedKey::Subscriptions,
        &BrowsePage {
            videos: vec![video("vidCached01", "Cached", CH_A)],
            continuation: Some("next".to_owned()),
            ..BrowsePage::default()
        },
        true,
        NOW,
    );
    assert_eq!(
        store.save_feed_cache(&cache, false).unwrap(),
        StoreWrite::Written
    );

    assert_eq!(store.load_user_state().unwrap(), state);
    assert_eq!(store.load_feed_cache(), cache);
    let state_text = fs::read_to_string(store.user_state_path()).unwrap();
    assert!(
        !state_text.contains("vidCached01"),
        "the cache stays out of the user state"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [store.user_state_path(), store.feed_cache_path()] {
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
    // A damaged state file is an error, never silently replaced by defaults.
    fs::write(store.user_state_path(), "{damaged").unwrap();
    assert_eq!(
        store.load_user_state().unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    // A damaged cache is just empty.
    fs::write(store.feed_cache_path(), "{damaged").unwrap();
    assert_eq!(store.load_feed_cache(), FeedCache::default());
}

#[test]
fn feed_cache_replaces_first_pages_appends_continuations_and_expires() {
    let mut cache = FeedCache::default();
    let page = |ids: &[&str], next: Option<&str>| BrowsePage {
        videos: ids.iter().map(|id| video(id, id, CH_A)).collect(),
        continuation: next.map(str::to_owned),
        ..BrowsePage::default()
    };
    let key = FeedKey::Subscriptions;
    cache.store_page(
        &key,
        &page(&["vidAAAAAAA1", "vidAAAAAAA2"], Some("c1")),
        true,
        NOW,
    );
    cache.store_page(
        &key,
        &page(&["vidAAAAAAA2", "vidAAAAAAA3"], None),
        false,
        NOW + 30,
    );
    let feed = cache.feed(&key).unwrap();
    assert_eq!(
        feed.videos
            .iter()
            .map(|v| v.video_id.as_str())
            .collect::<Vec<_>>(),
        ["vidAAAAAAA1", "vidAAAAAAA2", "vidAAAAAAA3"]
    );
    assert_eq!(feed.continuation, None);
    assert_eq!(
        feed.fetched_at_unix, NOW,
        "a continuation keeps the first page's time"
    );
    assert!(cache.is_fresh(&key, NOW + 599));
    assert!(!cache.is_fresh(&key, NOW + 600));

    cache.store_page(&key, &page(&["vidAAAAAAA9"], None), true, NOW + 700);
    assert_eq!(cache.feed(&key).unwrap().videos.len(), 1);

    let search = FeedKey::search("  Proxmox ZFS ");
    assert_eq!(search.as_key(), "search:proxmox zfs");
    assert_eq!(FeedKey::parse(&search.as_key()), Some(search.clone()));
    cache.store_page(&search, &page(&["vidSearch01"], None), true, NOW + 800);
    assert!(cache.feed(&search).is_some());
    cache.prune(NOW + 800 + 7 * 86_400 + 1);
    assert!(cache.feed(&search).is_none(), "week-old feeds are pruned");
    assert!(cache.feed(&key).is_none());
}

#[test]
fn history_ingest_derives_completion_abandon_and_rewatch() {
    let mut state = YoutubeUserState::default();
    let mut history = History::default();
    let entry = |position: f64, duration: f64, finished: bool, at: i64| FileEntry {
        position,
        duration,
        finished,
        updated_at_unix: at,
        ..FileEntry::default()
    };
    history.files.insert(
        "https://www.youtube.com/watch?v=vidDone0001".to_owned(),
        entry(590.0, 600.0, false, NOW),
    );
    history.files.insert(
        "https://youtu.be/vidQuit0001".to_owned(),
        entry(30.0, 600.0, false, NOW),
    );
    history.files.insert(
        "/media/films/local.mkv".to_owned(),
        entry(10.0, 100.0, false, NOW),
    );
    let changed = state.ingest_history(&history, |id| {
        (id == "vidDone0001").then(|| CH_A.to_owned())
    });
    assert_eq!(changed, 2);
    let done = &state.watch_metrics["vidDone0001"];
    assert!(done.completed && !done.early_abandon);
    assert_eq!(done.channel_id.as_deref(), Some(CH_A));
    let quit = &state.watch_metrics["vidQuit0001"];
    assert!(quit.early_abandon && !quit.completed);
    assert_eq!(state.watch_metrics.len(), 2);

    // Same history again: nothing newer.
    assert_eq!(state.ingest_history(&history, |_| None), 0);
    // A playback an hour later is a rewatch.
    assert!(state.record_watch("vidDone0001", None, 300.0, 600.0, false, NOW + 3_600));
    let done = &state.watch_metrics["vidDone0001"];
    assert_eq!(done.watch_count, 2);
    assert!(done.completed, "completion is sticky");
    assert_eq!(done.channel_id.as_deref(), Some(CH_A));
    // Within the same session it does not count again.
    assert!(state.record_watch("vidDone0001", None, 400.0, 600.0, false, NOW + 3_700));
    assert_eq!(state.watch_metrics["vidDone0001"].watch_count, 2);
}

#[test]
fn a_brief_reopen_keeps_a_half_watched_video_in_progress() {
    let mut state = YoutubeUserState::default();
    assert!(state.record_watch("vidHalf0001", Some(CH_A), 300.0, 600.0, false, NOW));
    // Reopened an hour later and closed at once.
    assert!(state.record_watch("vidHalf0001", None, 6.0, 600.0, false, NOW + 3_600));
    let metrics = &state.watch_metrics["vidHalf0001"];
    assert_eq!(metrics.watch_count, 2);
    assert_eq!(metrics.completion_ratio, 0.5, "the peak is kept");
    assert!(!metrics.early_abandon && !metrics.completed);
    let card = video("vidHalf0001", "Half", CH_A);
    assert_eq!(
        crate::youtube_ranker::watch_status(&card, &state),
        crate::youtube_ranker::WatchStatus::InProgress { percent: 50 }
    );
}

#[test]
fn merging_watch_metrics_never_loses_completion_or_the_channel() {
    let mut desktop = YoutubeUserState::default();
    desktop.record_watch("vidDone0001", Some(CH_A), 600.0, 600.0, true, NOW);
    // The laptop opened the same video later for a moment, without a channel.
    let mut laptop = YoutubeUserState::default();
    laptop.record_watch("vidDone0001", None, 5.0, 600.0, false, NOW + 7_200);

    let mut merged = desktop.clone();
    let summary = merged.merge_from(laptop.clone());
    assert_eq!(summary.watch_metrics, 1);
    let metrics = &merged.watch_metrics["vidDone0001"];
    assert!(metrics.completed, "completion is sticky across devices");
    assert!(!metrics.early_abandon);
    assert_eq!(metrics.channel_id.as_deref(), Some(CH_A));
    assert_eq!(metrics.completion_ratio, 1.0);
    assert_eq!(metrics.last_watched_at_unix, NOW + 7_200);
    assert_eq!(metrics.watch_count, 1);

    // The other direction gives the same record, and merging again is a no-op.
    let mut reverse = laptop;
    reverse.merge_from(desktop);
    assert_eq!(reverse.watch_metrics, merged.watch_metrics);
    let again = merged.clone();
    assert_eq!(merged.merge_from(again), MergeSummary::default());
}

#[test]
fn the_same_saved_topic_from_two_devices_merges_into_one() {
    let mut desktop = YoutubeUserState::default();
    let desktop_id = desktop.add_saved_topic("proxmox zfs", None, NOW).unwrap();
    let mut laptop = YoutubeUserState::default();
    let laptop_id = laptop
        .add_saved_topic("Proxmox ZFS", Some(GROUP_TECH), NOW + 10)
        .unwrap();
    assert_ne!(desktop_id, laptop_id);

    let mut merged = desktop.clone();
    let summary = merged.merge_from(laptop.clone());
    assert_eq!(summary.saved_topics, 1);
    let topics: Vec<&SavedTopic> = merged.active_saved_topics().collect();
    assert_eq!(topics.len(), 1);
    assert_eq!(
        topics[0].group_id.as_deref(),
        Some(GROUP_TECH),
        "newer wins"
    );
    let id = desktop_id.as_str().min(laptop_id.as_str()).to_owned();
    assert_eq!(topics[0].id, id);

    // Both devices converge on the same record.
    let mut reverse = laptop;
    reverse.merge_from(desktop);
    assert_eq!(reverse.saved_topics, merged.saved_topics);

    // Removing it on one side removes it everywhere.
    assert!(merged.remove_saved_topic(&id, NOW + 20));
    reverse.merge_from(merged.clone());
    assert_eq!(reverse.active_saved_topics().count(), 0);
}

#[test]
fn import_normalizes_topics_keywords_and_taste_words() {
    let doc = serde_json::json!({
        "version": 1,
        "saved_topics": [
            {"id": "t-b", "query": "  Proxmox   ZFS ", "updated_at_unix": 5},
            {"id": "t-a", "query": "proxmox zfs", "group_id": "tech", "updated_at_unix": 9}
        ],
        "hidden_keywords": {
            "Reaction": {"hidden": true, "updated_at_unix": 3},
            "reaction ": {"hidden": false, "updated_at_unix": 2}
        },
        "taste_signals": [
            {"target": {"kind": "keyword", "value": "Home  Lab"}, "polarity": "more", "updated_at_unix": 1},
            {"target": {"kind": "video", "value": "vidRated001"}, "polarity": "less",
             "keywords": ["Kernel", "  "], "updated_at_unix": 1}
        ]
    });
    let mut state = YoutubeUserState::default();
    import_state_json(&mut state, &doc.to_string(), ImportMode::Replace).unwrap();
    assert_eq!(state.saved_topics.len(), 1);
    assert_eq!(state.saved_topics[0].id, "t-a");
    assert_eq!(state.saved_topics[0].query, "proxmox zfs");
    assert_eq!(state.saved_topics[0].group_id.as_deref(), Some("tech"));
    assert_eq!(state.hidden_keywords().collect::<Vec<_>>(), ["reaction"]);
    assert_eq!(state.hidden_keywords.len(), 1);
    assert!(
        state
            .taste(&TasteTarget::Keyword("home lab".to_owned()))
            .is_some()
    );
    let video = state
        .taste(&TasteTarget::Video("vidRated001".to_owned()))
        .unwrap();
    assert_eq!(video.keywords, ["kernel"]);
}

#[test]
fn a_continuation_for_an_uncached_feed_is_kept_not_pruned() {
    let mut cache = FeedCache::default();
    let page = BrowsePage {
        videos: vec![video("vidOrphan01", "Orphan", CH_A)],
        ..BrowsePage::default()
    };
    cache.store_page(&FeedKey::Subscriptions, &page, false, NOW);
    let feed = cache.feed(&FeedKey::Subscriptions).unwrap();
    assert_eq!(feed.fetched_at_unix, NOW);
    assert_eq!(feed.videos.len(), 1);
}

#[test]
fn youtube_paused_ticks_do_not_change_metrics() {
    let mut state = YoutubeUserState::default();
    let id = "vidHalf0001";
    assert!(state.record_watch(id, None, 849., 1000., false, NOW));
    let before = state.clone();
    for elapsed in [10, 20, 3600] {
        assert!(!state.record_watch(id, None, 849., 1000., false, NOW + elapsed));
    }
    assert_eq!(state, before);
    assert!(state.record_watch(id, None, 850., 1000., false, NOW + 3610));
    assert!(state.watch_metrics[id].completed);
    assert!(!state.record_watch(id, None, 851., 1000., false, NOW + 3620));
    assert!(state.record_watch(id, None, 855., 1000., false, NOW + 3630));
}

#[test]
fn youtube_merge_rejects_combined_limits_atomically() {
    for (count, padding) in [(25_001, 0), (16_000, 500)] {
        let make = |prefix: char| {
            let mut state = YoutubeUserState::default();
            for i in 0..count {
                state.hidden_keywords.insert(
                    format!("{prefix}{i}{}", "a".repeat(padding)),
                    KeywordMark {
                        hidden: true,
                        updated_at_unix: NOW,
                    },
                );
            }
            state
        };
        let mut state = make('a');
        let before = state.clone();
        let json = export_state_json(&make('b'));
        assert!(json.len() < MAX_STATE_BYTES);
        assert_eq!(
            import_state_json(&mut state, &json, ImportMode::Merge),
            Err(ImportError::TooLarge)
        );
        assert_eq!(state, before);
    }
}

#[test]
fn finished_playback_clears_older_unviewed_override_and_marks_watched() {
    use crate::youtube_ranker::{WatchStatus, watch_status};

    let mut manager = YoutubeManager::new(YoutubeUserState::default(), false);
    let item = video("vidRewatch1", "Rewatch", CH_A);

    // User previously marked the video Unviewed at NOW.
    assert_eq!(
        manager.apply(
            TriageAction::MarkViewed {
                video_id: item.video_id.clone(),
                state: ViewedOverride::Unviewed,
            },
            NOW,
        ),
        Ok(true)
    );
    assert_eq!(watch_status(&item, manager.state()), WatchStatus::Unwatched);

    // An older history entry must NOT clear the newer manual Unviewed override.
    assert!(manager.record_playback(&item.video_id, Some(CH_A), 600.0, 600.0, true, NOW - 60));
    assert_eq!(
        watch_status(&item, manager.state()),
        WatchStatus::Unwatched,
        "older completion must not override a newer manual Unviewed mark"
    );

    // Finishing the video AFTER the Unviewed mark clears the stale override and marks it Viewed.
    assert!(manager.record_playback(&item.video_id, Some(CH_A), 0.0, 600.0, true, NOW + 120));
    assert_eq!(
        watch_status(&item, manager.state()),
        WatchStatus::Viewed,
        "finishing a YouTube video must mark it Viewed even after an earlier Unviewed mark"
    );
    assert_eq!(manager.state().viewed_override(&item.video_id), None);

    // Negative control: Private Session must refuse to record completion or clear Unviewed.
    let mut private_manager = YoutubeManager::new(YoutubeUserState::default(), true);
    assert!(!private_manager.record_playback(
        &item.video_id,
        Some(CH_A),
        0.0,
        600.0,
        true,
        NOW + 180
    ));
    assert_eq!(
        watch_status(&item, private_manager.state()),
        WatchStatus::Unwatched
    );
}

#[test]
fn stopping_past_the_completion_mark_leaves_the_unwatched_list() {
    use crate::youtube_ranker::{WatchStatus, watch_status};

    let mut manager = YoutubeManager::new(YoutubeUserState::default(), false);
    let item = video("vidCredits1", "Credits", CH_A);
    assert!(manager.record_playback(&item.video_id, Some(CH_A), 300.0, 600.0, false, NOW));
    assert!(!manager.state().is_completed(&item.video_id));
    assert!(matches!(
        watch_status(&item, manager.state()),
        WatchStatus::InProgress { .. }
    ));

    // Stopped in the closing credits, never reaching the end of the file.
    assert!(manager.record_playback(&item.video_id, Some(CH_A), 560.0, 600.0, false, NOW + 30));
    assert!(manager.state().is_completed(&item.video_id));
    assert_eq!(watch_status(&item, manager.state()), WatchStatus::Viewed);
}

#[test]
fn a_marked_video_does_not_keep_the_accounts_progress() {
    let mut manager = YoutubeManager::new(YoutubeUserState::default(), false);
    let video = FeedVideo {
        video_id: "vidLegacy01".into(),
        yt_watched_percent: Some(40),
        ..FeedVideo::default()
    };
    let later = TriageAction::WatchLater {
        video: video.clone(),
        present: true,
        index: None,
    };
    let star = TriageAction::Favorite {
        video,
        starred: true,
    };
    assert_eq!(manager.apply(later, NOW), Ok(true));
    assert_eq!(manager.apply(star, NOW), Ok(true));
    assert!(!export_state_json(manager.state()).contains("yt_watched_percent"));
}

#[test]
fn a_page_of_channels_changes_the_list_only_with_the_last_one() {
    let page = |id: &str, next: Option<&str>| BrowsePage {
        channels: vec![FeedChannel {
            channel_id: id.into(),
            ..FeedChannel::default()
        }],
        continuation: next.map(str::to_owned),
        ..BrowsePage::default()
    };
    let mut cache = FeedCache::default();
    cache.store_channels(&page("a", None), true, NOW);
    cache.store_channels(&page("b", Some("next")), true, NOW + 10);
    assert_eq!(cache.channels[0].channel_id, "a");
    assert_eq!(cache.channels_fetched_at_unix, Some(NOW));
    cache.store_channels(&page("c", None), false, NOW + 20);
    let ids: Vec<&str> = cache
        .channels
        .iter()
        .map(|c| c.channel_id.as_str())
        .collect();
    assert_eq!(ids, ["b", "c"]);
    assert_eq!(cache.channels_fetched_at_unix, Some(NOW + 20));
}

#[test]
fn the_progress_of_an_account_in_an_older_cache_is_neither_shown_nor_left_by_a_clearing() {
    let dir = okp_test_fixtures::unique_temp_dir("okp-yt-manager-old-cache");
    let store = YoutubeManagerStore::new(dir.path());
    let mut cache = FeedCache::default();
    let key = FeedKey::Channel(CH_A.to_owned());
    let mut seen = video("vidCached01", "Cached", CH_A);
    seen.yt_watched_percent = Some(40);
    let page = BrowsePage {
        videos: vec![seen],
        ..BrowsePage::default()
    };
    cache.store_page(&key, &page, true, NOW);
    store.save_feed_cache(&cache, false).unwrap();
    let loaded = store.load_feed_cache();
    assert_eq!(
        loaded.feed(&key).unwrap().videos[0].yt_watched_percent,
        None
    );

    let on_disk = || fs::read_to_string(store.feed_cache_path()).unwrap();
    assert!(on_disk().contains("yt_watched_percent"));
    store.clear_watched(NOW).unwrap();
    assert!(!on_disk().contains("yt_watched_percent") && on_disk().contains("vidCached01"));
}

#[test]
fn a_clearing_replaces_a_cache_it_cannot_read_and_says_when_it_could_not() {
    let dir = okp_test_fixtures::unique_temp_dir("okp-yt-manager-unread-cache");
    let store = YoutubeManagerStore::new(dir.path());
    let path = store.feed_cache_path();
    store.clear_watched(NOW).unwrap();
    assert!(!path.exists(), "nothing there, nothing to clear");
    let of_another_version = r#"{"version": 99, "yt_watched_percent": 40}"#;
    for unread in [
        &b"{\"yt_watched_percent\": 40"[..],
        of_another_version.as_bytes(),
        b"\xff\"yt_watched_percent\"",
    ] {
        fs::write(&path, unread).unwrap();
        store.clear_watched(NOW).unwrap();
        let left = fs::read_to_string(&path).unwrap();
        assert!(!left.contains("yt_watched_percent"));
        assert_eq!(store.load_feed_cache(), FeedCache::default());
    }
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(store.clear_watched(NOW).is_err());
}

#[test]
fn the_lists_of_another_channel_go_and_what_was_read_without_the_account_stays() {
    let mut cache = FeedCache::default();
    let search = FeedKey::search("jazz");
    let page = |id: &str| BrowsePage {
        videos: vec![video(id, id, CH_A)],
        channels: vec![FeedChannel {
            channel_id: CH_A.to_owned(),
            ..FeedChannel::default()
        }],
        ..BrowsePage::default()
    };
    cache.claim("one");
    cache.store_page(&FeedKey::Subscriptions, &page("vidOne00001"), true, NOW);
    cache.store_channels(&page("vidOne00001"), true, NOW);
    cache.store_page(&search, &page("vidSearch01"), true, NOW);
    assert!(!cache.claim("one"));
    assert!(cache.claim("two"));
    assert_eq!(cache.owner(), "two");
    assert!(cache.feed(&FeedKey::Subscriptions).is_none());
    assert!(cache.channels.is_empty() && !cache.channels_fresh(NOW));
    assert!(cache.feed(&search).is_some());
}
