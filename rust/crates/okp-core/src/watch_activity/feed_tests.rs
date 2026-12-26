use super::*;
use crate::history::{FileEntry, History};

const NOW: i64 = 1_800_000_000;
/// Copies are matched by absolute paths alone, and Windows has none without a drive.
const FEATURE: &str = if cfg!(windows) {
    r"C:\media\Feature.mkv"
} else {
    "/media/Feature.mkv"
};

fn watch(history: &mut History, path: &str, position: f64, ago: i64) {
    history.files.insert(
        path.to_owned(),
        FileEntry {
            position,
            duration: 7200.0,
            updated_at_unix: NOW - ago,
            ..Default::default()
        },
    );
}

fn remote(id: &str, ago: i64) -> HistoryCandidate {
    HistoryCandidate {
        id: id.repeat(64),
        title: "Episode".to_owned(),
        category: HistoryCategory::Series,
        position: 3120.0,
        duration: 7200.0,
        finished: false,
        updated_at_unix: NOW - ago,
        series_id: Some("e".repeat(64)),
        device: None,
        next_episode: false,
        preview_from: Some(180.0),
        equivalent_paths: vec![],
    }
}

fn feed<'a>(history: &'a History, remote: &'a [HistoryCandidate]) -> WatchFeed<'a> {
    WatchFeed {
        history,
        remote,
        now: NOW,
        retention_days: 0,
        utc_offset_seconds: 0,
    }
}

#[test]
fn a_newer_video_leads_even_when_an_episode_and_a_movie_can_resume() {
    let mut history = History::default();
    watch(&mut history, "https://youtu.be/interview", 720.0, 1);
    watch(&mut history, "Evening (2020).mkv", 2200.0, 500);
    watch(&mut history, "Old film.mkv", 1500.0, 800);
    let remote = [remote("a", 300)];
    let rows = feed(&history, &remote).shelf(3, |_| true);
    assert_eq!(rows[0].category, HistoryCategory::Youtube);
    assert_eq!(rows[1].remote_id.as_deref(), Some(remote[0].id.as_str()));
    assert_eq!(rows[1].preview_from, Some(180.0));
    assert_eq!(rows[2].item.path, "Evening (2020).mkv");
    assert_eq!(feed(&history, &remote).shelf(48, |_| true).len(), 4);
}

#[test]
fn home_and_history_agree_after_fifteen_videos_and_an_older_resume_point() {
    let mut movie = remote("b", 2 * 86400);
    movie.category = HistoryCategory::Movie;
    movie.series_id = None;
    movie.title = "Older movie".into();
    let remote = [movie];
    let mut history = History::default();
    let video = |i| format!("https://www.youtube.com/watch?v=watch{i:06}");
    for i in 1..=15 {
        watch(&mut history, &video(i), 0.0, 15 - i);
        history.files.get_mut(&video(i)).unwrap().finished = true;
    }
    for (finished, position, resume) in [
        (true, 0.0, None),
        (false, 4.0, None),
        (false, 450.0, Some(450.0)),
    ] {
        let newest = history.files.get_mut(&video(15)).unwrap();
        newest.finished = finished;
        newest.position = position;
        let model = feed(&history, &remote);
        let timeline = model.timeline("", None, 16);
        let rows = model.shelf(16, |_| true);
        assert_eq!(model.shelf(1, |_| true)[0].item.path, video(15));
        assert_eq!(rows.len(), 16);
        assert_eq!(rows[0].resume_from, resume);
        assert_eq!(rows[0].recent, resume.is_none());
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row.item.path, timeline.rows[i].item.path);
            if i < 15 {
                assert_eq!(row.item.path, video(15 - i as i64));
            }
        }
        assert_eq!(rows[15].resume_from, Some(3120.0));
        assert!(!rows[15].recent);
    }
    assert!(history.edit_view(&video(15), Edit::ContinueHidden(true)));
    assert_eq!(
        feed(&history, &remote).shelf(1, |p| p != video(14))[0]
            .item
            .path,
        video(13)
    );
    let mut fresh_movie = remote[0].clone();
    fresh_movie.updated_at_unix = NOW + 1;
    assert_eq!(
        feed(&history, &[fresh_movie]).shelf(1, |_| true)[0].category,
        HistoryCategory::Movie
    );
}

#[test]
fn next_episode_is_a_suggestion_and_never_an_invented_viewing() {
    let mut history = History::default();
    watch(&mut history, "Feature.mkv", 1200.0, 600);
    let mut finished = remote("a", 120);
    finished.finished = true;
    let mut next = remote("b", 120);
    next.next_episode = true;
    next.position = 0.0;
    let remote = [finished, next];
    let model = feed(&history, &remote);
    let shelf = model.shelf(3, |_| true);
    assert!(shelf[0].next_episode);
    assert_eq!(shelf.len(), 2);
    let history = model.timeline("", None, 24);
    assert_eq!(history.rows.len(), 2);
    assert_eq!(history.rows[0].remote_id.as_ref(), Some(&remote[0].id));
    assert!(history.rows[0].resume_from.is_none());
}

#[test]
fn dismissal_is_scoped_to_the_series_and_profile_and_survives_a_restart() {
    let mut history = History::default();
    let mut episodes = [remote("a", 120), remote("b", 600)];
    assert!(
        history
            .remote_dismissals
            .set_hidden(&"e".repeat(64), NOW - 120, false, true)
    );
    assert!(
        !history
            .remote_dismissals
            .set_hidden("not a digest", NOW, true, true)
    );
    let json = serde_json::to_string(&history).unwrap();
    assert!(!json.contains("Episode"));
    let history = History::load(&json).unwrap();
    assert!(feed(&history, &episodes).shelf(3, |_| true).is_empty());
    let timeline = feed(&history, &episodes).timeline("", None, 100);
    assert_eq!(timeline.rows.len(), 2);
    assert!(
        timeline.rows[0]
            .group
            .as_deref()
            .unwrap()
            .starts_with("series:")
    );
    assert_eq!(timeline.rows[0].group, timeline.rows[1].group);
    episodes[0].series_id = Some("f".repeat(64));
    assert_eq!(feed(&history, &episodes).shelf(3, |_| true).len(), 1);
    episodes[0].series_id = Some("e".repeat(64));
    episodes[0].updated_at_unix = NOW;
    assert_eq!(feed(&history, &episodes).shelf(3, |_| true).len(), 1);
}

#[test]
fn recents_and_category_corrections_never_erase_resume_or_promote_hidden_views() {
    let mut history = History::default();
    let series = "Drama.S01E03.mkv";
    watch(&mut history, "Drama.S01E02.mkv", 720.0, 900);
    watch(&mut history, series, 3120.0, 600);
    watch(&mut history, "Feature.mkv", 0.0, 120);
    history.files.get_mut("Feature.mkv").unwrap().finished = true;
    assert!(history.edit_view(series, Edit::ContinueHidden(true)));
    let rows = feed(&history, &[]).shelf(3, |_| true);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].recent);
    assert_eq!(rows[0].category, HistoryCategory::Movie);
    assert!(history.edit_view("Feature.mkv", Edit::Category(Some(HistoryCategory::Other))));
    let timeline = feed(&history, &[]).timeline("", Some(HistoryCategory::Other), 20);
    assert_eq!(timeline.rows.len(), 1);
    assert_eq!(timeline.rows[0].item.path, "Feature.mkv");
    assert_eq!(history.resume_position(series), Some(3120.0));
    assert!(history.edit_view(series, Edit::HistoryHidden(true)));
    assert!(
        feed(&history, &[])
            .timeline("S01E03", None, 20)
            .rows
            .is_empty()
    );
    assert_eq!(history.resume_position(series), Some(3120.0));
}

#[test]
fn short_views_expand_to_distinct_files_and_the_time_filter_does_not_guess_devices() {
    let mut history = History::default();
    for i in 0..12 {
        watch(&mut history, &format!("clip-{i}.mp4"), 4.0, i * 12);
    }
    let mut tv = remote("a", 86_400);
    tv.device = Some("Living Room TV".to_owned());
    let remote = [tv, remote("b", 86_460)];
    let all = feed(&history, &remote).timeline("", None, 100);
    let first = &all.rows[0].group;
    assert!(first.as_deref().unwrap().starts_with("short:"));
    assert!(all.rows[..12].iter().all(|row| &row.group == first));
    let filtered = feed(&history, &remote).timeline("вчера на телевизоре", None, 100);
    assert_eq!(filtered.filters, "Yesterday · TV");
    assert_eq!(filtered.rows.len(), 1);
    assert_eq!(filtered.rows[0].device.as_deref(), Some("Living Room TV"));
    assert_eq!(
        feed(&history, &remote)
            .timeline("clip-11", None, 10)
            .rows
            .len(),
        1
    );
}

#[test]
fn the_title_is_not_a_timeline_identity() {
    let mut history = History::default();
    watch(&mut history, "Feature.mkv", 60.0, 40);
    let mut movie = remote("b", 120);
    movie.title = "Feature".to_owned();
    movie.category = HistoryCategory::Movie;
    movie.duration = 6780.0;
    movie.series_id = None;
    let timeline = feed(&history, &[movie]).timeline("feature", None, 20);
    assert_eq!(timeline.rows.len(), 2);
    assert_eq!(timeline.rows[0].item.position, 60.0);
    assert_eq!(timeline.rows[1].resume_from, Some(3120.0));
}

#[test]
fn verified_copies_expand_at_the_latest_date_without_moving_positions_between_views() {
    let mut history = History::default();
    let path = FEATURE;
    watch(&mut history, path, 1560.0, 10);
    watch(&mut history, "/media/Another.mkv", 720.0, 20);
    let mut movie = remote("b", 86_400);
    movie.category = HistoryCategory::Movie;
    movie.series_id = None;
    movie.equivalent_paths.push(path.to_owned());
    let remote = [movie];
    let model = feed(&history, &remote);
    let rows = model.timeline("", None, 20).rows;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].item.path, path);
    assert_eq!(rows[0].group, Some(format!("copies:{}", remote[0].id)));
    assert_eq!(rows[1].group, rows[0].group);
    assert_eq!(rows[1].remote_id.as_ref(), Some(&remote[0].id));
    assert_eq!(rows[1].item.updated_at_unix, NOW - 86_400);
    assert_eq!(rows[0].resume_from, Some(1560.0));
    assert_eq!(rows[1].resume_from, Some(3120.0));
    let first_page = model.timeline("", None, 1);
    assert!(first_page.more);
    assert_eq!(first_page.rows.len(), 2);
    assert_eq!(model.timeline("feature", None, 20).rows.len(), 2);
    let local_only = model.timeline("episode local", None, 20);
    assert_eq!(local_only.rows.len(), 1);
    assert_eq!(local_only.rows[0].item.path, path);
    let filtered = model.timeline("yesterday", None, 20).rows;
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].group, None);
    assert_eq!(filtered[0].remote_id.as_ref(), Some(&remote[0].id));
    let shelf = model.shelf(3, |_| true);
    assert_eq!(shelf.len(), 2);
    assert_eq!(shelf[0].item.path, path);
    assert_eq!(
        model.shelf(3, |key| key != path)[1].remote_id.as_ref(),
        Some(&remote[0].id)
    );
    assert!(history.edit_view(path, Edit::ContinueHidden(true)));
    assert_eq!(feed(&history, &remote).shelf(3, |_| true).len(), 1);
}

#[test]
fn finished_short_clips_can_be_grouped_but_completed_features_stay_separate() {
    let mut history = History::default();
    for (path, duration) in [
        ("clip.mp4", 8.0),
        ("clip2.mp4", 14.0),
        ("feature.mkv", 7200.0),
    ] {
        watch(&mut history, path, 0.0, 10);
        let entry = history.files.get_mut(path).unwrap();
        entry.finished = true;
        entry.duration = duration;
    }
    let rows = feed(&history, &[]).timeline("", None, 20).rows;
    assert_eq!(rows.len(), 3);
    assert!(
        rows[0]
            .group
            .as_deref()
            .is_some_and(|key| key.starts_with("short:"))
    );
    assert_eq!(rows[0].group, rows[1].group);
    assert_eq!(rows[2].group, None);
}

#[test]
fn ambiguous_and_nonlocal_copy_claims_never_merge() {
    let mut history = History::default();
    let path = FEATURE;
    let url = "https://example.org/Feature.mkv";
    watch(&mut history, path, 1560.0, 10);
    watch(&mut history, url, 1320.0, 20);
    let mut movies = [remote("a", 30), remote("b", 40)];
    for movie in &mut movies {
        movie.category = HistoryCategory::Movie;
        movie.series_id = None;
        movie.equivalent_paths = vec![path.to_owned()];
    }
    movies[0].equivalent_paths.push(url.to_owned());
    let model = feed(&history, &movies);
    assert!(
        model
            .timeline("", None, 20)
            .rows
            .iter()
            .all(|row| row.group.is_none())
    );
    assert_eq!(model.shelf(10, |_| true).len(), 4);
}

#[test]
fn clips_and_concerts_accept_manual_corrections_and_device_filters() {
    let mut history = History::default();
    let clip = "/media/IMG_1234.MOV";
    let concert = "/media/Winter concert (2025).mkv";
    watch(&mut history, clip, 12.0, 50);
    let camera = history.files.get_mut(clip).unwrap();
    camera.duration = 74.0;
    camera.view.device = Some("Mac".into());
    watch(&mut history, concert, 1200.0, 86_400);
    let model = feed(&history, &[]);
    let clips = model.timeline("клипы на Mac", None, 10);
    assert_eq!(clips.filters, "Clips · Mac");
    assert_eq!(clips.rows.len(), 1);
    assert_eq!(clips.rows[0].item.path, clip);
    let concerts = model.timeline("yesterday concerts", None, 10);
    assert_eq!(concerts.rows.len(), 1);
    assert_eq!(concerts.rows[0].item.path, concert);
    assert!(history.edit_view(clip, Edit::Category(Some(HistoryCategory::Concert))));
    let history = History::load(&serde_json::to_string(&history).unwrap()).unwrap();
    let model = feed(&history, &[]);
    assert!(model.timeline("clips", None, 10).rows.is_empty());
    assert_eq!(
        model
            .timeline("", Some(HistoryCategory::Concert), 10)
            .rows
            .len(),
        2
    );
    assert_eq!(history.resume_position(clip), Some(12.0));
}
