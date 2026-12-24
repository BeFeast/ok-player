//! Pure selection rules for the welcome "Continue watching" shelf.
//!
//! Linux uses this module for reusable history ranking, welcome-shelf selection, and search
//! matching so the GTK shell only renders the resulting model. Private sessions gate writes,
//! not reads: persisted recents remain available while recording is paused.

use crate::history::{FileEntry, History};
use crate::history_format::{self, HistoryStateKind};
use crate::playlist::{PlaylistItem, history_key_display};

/// A history row prepared for either the welcome shelf or the full History surface.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryItem {
    pub path: String,
    pub title: String,
    pub location: String,
    pub position: f64,
    pub duration: f64,
    pub progress: f64,
    pub state_kind: HistoryStateKind,
    pub state_label: String,
    pub updated_at_unix: i64,
    pub poster_path: Option<String>,
    /// When the file at `poster_path` was written, set by the shell that looks it up: a poster
    /// can be replaced under the same name, and the item then shows another picture.
    pub poster_modified: Option<std::time::SystemTime>,
}

impl HistoryItem {
    /// Recover the original load route from this persisted history identity.
    pub fn source(&self) -> PlaylistItem {
        PlaylistItem::from_history_key(&self.path)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum WelcomeShelf {
    Empty,
    Items(Vec<HistoryItem>),
}

/// Select the newest history rows for the welcome surface, by last-opened recency alone.
pub fn select(history: &History, limit: usize) -> WelcomeShelf {
    select_where(history, limit, |_| true)
}

/// Select the newest rows whose paths pass the shell-supplied availability check.
/// Availability is injected because filesystem and network probing are platform concerns,
/// while filtering before ranking and limiting must remain shared and deterministic.
///
/// Membership is last-opened recency, not resumable progress (#776): the shelf is "pick up
/// where you left off — or open something new", so a finished file stays on it. A finished
/// row carries [`HistoryStateKind::Finished`] — shells render that state instead of a
/// time-left chip — and reopens from zero because [`History::resume_position`] refuses
/// finished entries.
pub fn select_where(
    history: &History,
    limit: usize,
    mut is_listable: impl FnMut(&str) -> bool,
) -> WelcomeShelf {
    let items = sorted_items(history)
        .into_iter()
        .filter(|item| is_listable(&item.path))
        .take(limit)
        .collect::<Vec<_>>();

    if items.is_empty() {
        WelcomeShelf::Empty
    } else {
        WelcomeShelf::Items(items)
    }
}

/// Return all history rows newest-first, filtered by title, location, or full path.
pub fn search(history: &History, query: &str) -> Vec<HistoryItem> {
    search_where(history, query, |_| true)
}

/// Return listable history rows newest-first, filtered by title, location, or full path.
pub fn search_where(
    history: &History,
    query: &str,
    mut is_listable: impl FnMut(&str) -> bool,
) -> Vec<HistoryItem> {
    let query = query.trim().to_lowercase();
    sorted_items(history)
        .into_iter()
        .filter(|item| is_listable(&item.path))
        .filter(|item| {
            query.is_empty()
                || item.title.to_lowercase().contains(&query)
                || item.location.to_lowercase().contains(&query)
                || item.path.to_lowercase().contains(&query)
        })
        .collect()
}

/// Longest opening part that does not count in a sound file.
const SOUND_OPENING_SECONDS: f64 = 60.0;
/// Longest opening part that does not count in anything else: 5% of a two-hour film.
const VIDEO_OPENING_SECONDS: f64 = 360.0;

/// End of the opening part that does not count as started: the first 5%, but at most a minute
/// of sound and six minutes of video, so a long recording keeps its place (#1591).
///
/// `key` is the history key. Sound is what [`crate::media_formats::is_audio`] says by the
/// file extension, with or without a cover picture. Everything else, such as a web page or a
/// stream without a file name, gets the video limit. The Windows shell has its own copy;
/// `tests/fixtures/resume_opening.json` holds both to the same cases.
pub fn opening_end(key: &str, duration: f64) -> f64 {
    let limit = if crate::media_formats::is_audio(key) {
        SOUND_OPENING_SECONDS
    } else {
        VIDEO_OPENING_SECONDS
    };
    (duration * 0.05).min(limit)
}

/// Whether the record under `key` has a useful resume point: past the opening part
/// ([`opening_end`]), before the completion window, unfinished, and backed by finite progress
/// values. This is the resume rule only — the welcome shelf no longer filters on it (#776);
/// shelf membership is recency alone.
pub fn is_resumable(key: &str, entry: &FileEntry) -> bool {
    !entry.finished
        && entry.duration.is_finite()
        && entry.duration > 0.0
        && entry.position.is_finite()
        && entry.position > opening_end(key, entry.duration)
        && entry.position < completion_start(entry.duration)
}

/// Start of the completion window. Long media uses the final 30 seconds; short media uses
/// the final 5%, matching the Linux resume policy.
pub fn completion_start(duration: f64) -> f64 {
    (duration * 0.95).max(duration - 30.0)
}

/// Compact runtime label for cards and rows.
pub fn runtime_label(duration: f64) -> String {
    let total_minutes = (duration.max(0.0) / 60.0).floor() as i64;
    let hours = total_minutes / 60;
    let minutes = total_minutes % 60;
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{}m", minutes.max(1))
    }
}

fn sorted_items(history: &History) -> Vec<HistoryItem> {
    let mut items = history
        .files
        .iter()
        .filter(|(_, entry)| !entry.view.hidden_from_history)
        .map(|(path, entry)| presentation_item(path, entry))
        .collect::<Vec<_>>();
    items.sort_by(|left, right| {
        right
            .updated_at_unix
            .cmp(&left.updated_at_unix)
            .then_with(|| left.path.cmp(&right.path))
    });
    items
}

pub(crate) fn presentation_item(path: &str, entry: &FileEntry) -> HistoryItem {
    let state = history_format::derive_state(path, entry.position, entry.duration, entry.finished);
    // A path that is not UTF-8 is keyed exactly; rows show its display string.
    let shown = history_key_display(path);
    let title = entry.title.as_deref().unwrap_or_default().trim();
    let jellyfin = crate::jellyfin::is_direct_play(path)
        || ((path.starts_with("https://") || path.starts_with("http://"))
            && path.split('?').next().is_some_and(|p| {
                p.to_ascii_lowercase().contains("/videos/") && p.ends_with("/stream")
            }));
    let title = if jellyfin
        && (title.is_empty() || title.eq_ignore_ascii_case("stream") || title == path)
    {
        let minutes = (entry.duration / 60.0).round() as u64;
        if minutes > 0 {
            format!("Jellyfin video · {minutes}m")
        } else {
            "Jellyfin video".into()
        }
    } else if crate::youtube_open::is_youtube_url(path)
        && !crate::youtube_access::is_video_title(title)
    {
        // Do not expose tracking parameters or write a stand-in to history.
        crate::youtube_access::youtube_video_id(path)
            .map_or_else(|| "YouTube".to_owned(), |id| format!("YouTube · {id}"))
    } else if title.is_empty() {
        audio_track_title(&shown, &path_title(&shown))
    } else {
        audio_track_title(&shown, title)
    };
    let folder = history_format::folder_label(&shown);
    HistoryItem {
        path: path.to_owned(),
        title,
        location: if jellyfin {
            "Jellyfin".into()
        } else if folder.is_empty() {
            shown.into_owned()
        } else {
            folder
        },
        position: entry.position,
        duration: entry.duration,
        progress: state.percent.clamp(0.0, 1.0),
        state_kind: state.kind,
        state_label: if state.kind == HistoryStateKind::Finished {
            "Finished".to_owned()
        } else {
            state.label
        },
        updated_at_unix: entry.updated_at_unix,
        poster_path: entry.poster_path.clone(),
        poster_modified: None,
    }
}

/// A song filed under its file name reads like one: `01 - Between Signals.flac` is
/// "Between Signals", as Music and Home name it. Only a title that is the file name itself
/// is changed; a tag title, a video, and a name without a leading track number are kept.
pub fn audio_track_title(path: &str, title: &str) -> String {
    let is_local_audio = !path.contains("://") && crate::media_formats::is_audio(path);
    if !is_local_audio || title != path_title(path) {
        return title.to_owned();
    }
    crate::music_library::parse_track_stem(title).1
}

/// The name a row gets from its file name alone, before any cleanup: the stem.
pub fn file_title(path: &str) -> String {
    path_title(path)
}

fn path_title(path: &str) -> String {
    let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let stem = file_name
        .rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map_or(file_name, |(stem, _)| stem);
    if stem.is_empty() {
        path.to_owned()
    } else {
        stem.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::FileEntry;
    use std::collections::BTreeMap;

    #[test]
    fn history_names_an_untitled_jellyfin_stream_without_exposing_its_url() {
        let mut row = entry(8.0, 1200.0, false, 1);
        row.title = Some("stream".into());
        let key = "https://example.org/Videos/1/stream?MediaSourceId=private";
        assert_eq!(presentation_item(key, &row).title, "Jellyfin video · 20m");
        row.title = Some("Night Ride".into());
        assert_eq!(presentation_item(key, &row).title, "Night Ride");
        assert_eq!(
            presentation_item("stream.mp4", &entry(0.0, 0.0, false, 0)).title,
            "stream"
        );
    }

    #[test]
    fn a_song_filed_under_its_file_name_is_named_like_the_song() {
        let song = "/home/user/Music/Night Harbour/Evening Transit/01 - Between Signals.flac";
        let mut row = entry(60.0, 180.0, false, 1);
        // Recorded with the file name, or with no title at all: the song's name.
        row.title = Some("01 - Between Signals".into());
        assert_eq!(presentation_item(song, &row).title, "Between Signals");
        row.title = None;
        assert_eq!(presentation_item(song, &row).title, "Between Signals");
        // A tag title is kept as it is, even one that starts with a number.
        row.title = Some("4 Minutes".into());
        assert_eq!(presentation_item(song, &row).title, "4 Minutes");
        // A video and a song without a track number keep the name they have.
        assert_eq!(
            presentation_item(
                "/home/user/Videos/2001 - A Space Odyssey.mkv",
                &entry(1.0, 9.0, false, 1)
            )
            .title,
            "2001 - A Space Odyssey"
        );
        assert_eq!(
            presentation_item(
                "/home/user/Downloads/Voice memo - soundcheck.mp3",
                &entry(1.0, 9.0, false, 1)
            )
            .title,
            "Voice memo - soundcheck"
        );
        // A name that is only a number stays a number.
        assert_eq!(
            presentation_item("/home/user/Music/07.flac", &entry(1.0, 9.0, false, 1)).title,
            "07"
        );
    }

    fn history<const N: usize>(entries: [(&str, FileEntry); N]) -> History {
        History {
            files: entries
                .into_iter()
                .map(|(path, entry)| (path.to_owned(), entry))
                .collect::<BTreeMap<_, _>>(),
            ..History::default()
        }
    }

    fn entry(position: f64, duration: f64, finished: bool, updated: i64) -> FileEntry {
        FileEntry {
            position,
            duration,
            finished,
            updated_at_unix: updated,
            ..FileEntry::default()
        }
    }

    #[test]
    fn select_keeps_every_item_by_recency_including_finished_ones() {
        // #776: a freshly finished file appears on the shelf ahead of older unfinished
        // ones, carrying its Finished state (rendered instead of a time-left chip) and an
        // empty progress bar; it reopens from zero because resume refuses finished
        // entries. Barely-started files are equally recency-ranked, not dropped.
        let history = history([
            ("/media/older.mkv", entry(120.0, 600.0, false, 10)),
            ("/media/finished.mkv", entry(0.0, 600.0, true, 40)),
            ("/media/barely.mkv", entry(20.0, 600.0, false, 30)),
            ("/media/newer.mkv", entry(240.0, 600.0, false, 20)),
        ]);

        let WelcomeShelf::Items(items) = select(&history, 10) else {
            panic!("expected shelf items");
        };
        assert_eq!(
            items
                .iter()
                .map(|item| item.title.as_str())
                .collect::<Vec<_>>(),
            vec!["finished", "barely", "newer", "older"]
        );
        assert_eq!(items[0].state_kind, HistoryStateKind::Finished);
        assert_eq!(items[0].state_label, "Finished");
        assert_eq!(items[0].progress, 0.0);
        assert_eq!(items[2].state_kind, HistoryStateKind::Progress);
    }

    #[test]
    fn unknown_duration_rows_rank_by_recency_but_never_resume() {
        // #796: an entry without a usable duration (live stream, length never read) is
        // listed like any other row, by recency, with the "Duration unknown" label and no
        // progress fill; it never offers a resume point however far it was played.
        let history = history([
            (
                "https://live.example.test/channel.m3u8",
                entry(1800.0, 0.0, false, 40),
            ),
            ("/media/progress.mkv", entry(240.0, 600.0, false, 30)),
            ("/media/nan.mkv", entry(90.0, f64::NAN, false, 20)),
            ("/media/finished.mkv", entry(0.0, 600.0, true, 10)),
        ]);

        let WelcomeShelf::Items(shelf) = select(&history, 10) else {
            panic!("expected shelf items");
        };
        let rows = search(&history, "");
        let paths = |items: &[HistoryItem]| {
            items
                .iter()
                .map(|item| item.path.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            paths(&shelf),
            paths(&rows),
            "shelf and History list the same rows"
        );
        assert_eq!(
            rows.iter()
                .map(|item| (
                    item.title.as_str(),
                    item.state_kind,
                    item.state_label.as_str()
                ))
                .collect::<Vec<_>>(),
            vec![
                ("channel", HistoryStateKind::Barely, "Duration unknown"),
                ("progress", HistoryStateKind::Progress, "6m left"),
                ("nan", HistoryStateKind::Barely, "Duration unknown"),
                ("finished", HistoryStateKind::Finished, "Finished"),
            ]
        );
        assert_eq!(rows[0].progress, 0.0);
        assert_eq!(rows[2].progress, 0.0);
        for (path, entry) in &history.files {
            let unknown = !(entry.duration.is_finite() && entry.duration > 0.0);
            if unknown {
                assert!(!is_resumable(path, entry), "{path} must not resume");
                assert_eq!(history.resume_position(path), None, "{path}");
            }
        }
        assert_eq!(history.resume_position("/media/progress.mkv"), Some(240.0));
    }

    /// The cases the Windows shell's copy of the rule is held to as well (HomeLeadTests.cs).
    #[test]
    fn home_history_and_the_player_agree_on_the_shared_opening_cases() {
        #[derive(serde::Deserialize)]
        struct Case {
            path: String,
            position: f64,
            duration: f64,
            resumes: bool,
        }
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/resume_opening.json");
        let json = std::fs::read_to_string(file).expect("the shared cases");
        let cases: Vec<Case> = serde_json::from_str(&json).expect("readable cases");
        assert!(!cases.is_empty());

        for Case {
            path,
            position,
            duration,
            resumes,
        } in cases
        {
            let what = format!("{path} at {position} of {duration}");
            let expected = resumes.then_some(position);
            let history = history([(path.as_str(), entry(position, duration, false, 10))]);
            assert_eq!(history.resume_position(&path), expected, "{what}");
            let row = &search(&history, "")[0];
            assert_eq!(
                row.state_kind == HistoryStateKind::Progress,
                resumes,
                "{what}"
            );
            let remembered = crate::launch_args::resolve_resume(None, Some(position)).unwrap();
            assert_eq!(
                remembered.seek_position(&path, duration),
                expected,
                "{what}"
            );
            // A position given at launch is never second-guessed.
            let explicit = crate::launch_args::resolve_resume(Some(position), Some(1.0)).unwrap();
            assert_eq!(
                explicit.seek_position(&path, duration),
                Some(position),
                "{what}"
            );
        }
    }

    #[test]
    fn persisted_items_remain_readable_while_private_recording_is_active() {
        let history = history([
            ("/media/a.mkv", entry(120.0, 600.0, false, 40)),
            ("/media/b.mkv", entry(120.0, 600.0, false, 30)),
            ("/media/c.mkv", entry(120.0, 600.0, false, 20)),
            ("/media/d.mkv", entry(120.0, 600.0, false, 10)),
        ]);

        let WelcomeShelf::Items(items) = select(&history, 10) else {
            panic!("expected persisted shelf items");
        };
        assert_eq!(items.len(), 4);
    }

    #[test]
    fn select_where_filters_before_applying_the_limit() {
        let history = history([
            ("/missing/newest.mkv", entry(120.0, 600.0, false, 40)),
            ("/missing/newer.mkv", entry(120.0, 600.0, false, 30)),
            ("/media/available.mkv", entry(120.0, 600.0, false, 20)),
            ("/media/older.mkv", entry(120.0, 600.0, false, 10)),
        ]);

        let WelcomeShelf::Items(items) =
            select_where(&history, 2, |path| !path.starts_with("/missing/"))
        else {
            panic!("expected shelf items");
        };
        assert_eq!(
            items
                .iter()
                .map(|item| item.title.as_str())
                .collect::<Vec<_>>(),
            vec!["available", "older"]
        );
    }

    #[test]
    fn search_matches_title_location_and_full_path_case_insensitively() {
        let mut titled = entry(120.0, 600.0, false, 40);
        titled.title = Some("The Interview".to_owned());
        let history = history([
            ("/shows/Season 02/interview.mkv", titled),
            ("/music/Live/song.flac", entry(20.0, 300.0, false, 30)),
            ("/films/Arrival.mkv", entry(0.0, 600.0, true, 20)),
            ("/clips/demo.mp4", entry(10.0, 60.0, false, 10)),
        ]);

        assert_eq!(search(&history, "INTERVIEW").len(), 1);
        assert_eq!(search(&history, "season 02").len(), 1);
        assert_eq!(search(&history, "/films/").len(), 1);
        assert_eq!(search(&history, "missing").len(), 0);
        assert_eq!(search(&history, "").len(), 4);
    }

    #[test]
    fn search_where_excludes_unlistable_rows() {
        let history = history([
            ("/missing/interview.mkv", entry(120.0, 600.0, false, 40)),
            ("/media/interview.mkv", entry(120.0, 600.0, false, 30)),
            ("/media/arrival.mkv", entry(120.0, 600.0, false, 20)),
            ("/media/demo.mkv", entry(120.0, 600.0, false, 10)),
        ]);

        let items = search_where(&history, "interview", |path| !path.starts_with("/missing/"));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, "/media/interview.mkv");
    }
}
