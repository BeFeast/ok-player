//! Ranking and grouping work on view metadata. A title or similar duration can
//! suggest a category, never a shared time line or a playable network route.
use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::history::{FileEntry, History};
use crate::history_format::{self, HistoryStateKind};
use crate::local_catalog::{VideoKind, classify_title, series_name};
use crate::playlist::PlaylistItem;
use crate::recents_shelf::{self, HistoryItem};
use crate::{media_formats, youtube_open};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HistoryCategory {
    Movie,
    Series,
    Youtube,
    Clip,
    Concert,
    Other,
}

/// A server snapshot is transient. The library session retains access control,
/// authentication and the route for replaying each opaque, profile-bound ID.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HistoryCandidate {
    pub id: String,
    pub title: String,
    pub category: HistoryCategory,
    pub position: f64,
    pub duration: f64,
    pub finished: bool,
    pub updated_at_unix: i64,
    pub series_id: Option<String>,
    pub device: Option<String>,
    #[serde(default)]
    pub next_episode: bool,
    pub preview_from: Option<f64>,
    /// Local copies verified by the connected library and still current at
    /// query time. Used only for display, never to authorise a progress write.
    #[serde(default)]
    pub equivalent_paths: Vec<String>,
}

#[derive(Clone, Default, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ViewOptions {
    pub category: Option<HistoryCategory>,
    pub hidden_from_continue: bool,
    pub hidden_from_history: bool,
    pub device: Option<String>,
}

impl ViewOptions {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Only opaque server IDs and the timestamp of the dismissed view. A newer
/// server event becomes visible automatically and never changes server data.
#[derive(Clone, Default, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct RemoteDismissals {
    history: BTreeMap<String, i64>,
    shelf: BTreeMap<String, i64>,
}

fn opaque(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

impl RemoteDismissals {
    pub(crate) fn history_hidden(&self, id: &str, when: i64) -> bool {
        self.history.get(id).is_some_and(|&stamp| stamp >= when)
    }

    pub(crate) fn shelf_hidden(&self, key: &str, when: i64) -> bool {
        self.shelf.get(key).is_some_and(|&stamp| stamp >= when)
    }

    pub fn is_empty(&self) -> bool {
        self.history.is_empty() && self.shelf.is_empty()
    }

    pub fn set_hidden(&mut self, id: &str, when: i64, from_history: bool, hidden: bool) -> bool {
        if !opaque(id) || when <= 0 {
            return false;
        }
        let entries = if from_history {
            &mut self.history
        } else {
            &mut self.shelf
        };
        if hidden {
            entries.insert(id.to_owned(), when) != Some(when)
        } else {
            entries.remove(id).is_some()
        }
    }

    pub(crate) fn prune(&mut self, cutoff: i64) -> usize {
        let before = self.history.len() + self.shelf.len();
        self.history.retain(|_, timestamp| *timestamp >= cutoff);
        self.shelf.retain(|_, timestamp| *timestamp >= cutoff);
        before - (self.history.len() + self.shelf.len())
    }
}

pub enum Edit {
    Category(Option<HistoryCategory>),
    ContinueHidden(bool),
    HistoryHidden(bool),
}

fn local_series(item: &HistoryItem) -> Option<String> {
    let PlaylistItem::Local(path) = item.source() else {
        return None;
    };
    let name = series_name(&item.title)?;
    // Keep separate folders apart. These hints only collapse a list, never
    // move a position between files, even within a single series.
    Some(format!(
        "{}:{}",
        path.parent()?.to_str()?,
        name.to_lowercase()
    ))
}

impl History {
    pub fn edit_view(&mut self, path: &str, edit: Edit) -> bool {
        let Some(entry) = self.files.get_mut(path) else {
            return false;
        };
        let original = entry.view.clone();
        match edit {
            Edit::Category(category) => entry.view.category = category,
            Edit::HistoryHidden(hidden) => entry.view.hidden_from_history = hidden,
            Edit::ContinueHidden(hidden) => {
                let series = local_series(&recents_shelf::presentation_item(path, entry));
                if let Some(series) = series {
                    let mut changed = false;
                    for (key, row) in &mut self.files {
                        if row.view.hidden_from_continue != hidden
                            && local_series(&recents_shelf::presentation_item(key, row)).as_ref()
                                == Some(&series)
                        {
                            row.view.hidden_from_continue = hidden;
                            changed = true;
                        }
                    }
                    return changed;
                }
                entry.view.hidden_from_continue = hidden;
            }
        }
        entry.view != original
    }
}

fn category(item: &HistoryItem, entry: &FileEntry) -> HistoryCategory {
    if let Some(kind) = entry.view.category {
        return kind;
    }
    if youtube_open::is_youtube_url(&item.path) {
        return HistoryCategory::Youtube;
    }
    if media_formats::is_audio(&item.path) {
        return HistoryCategory::Other;
    }
    if matches!(item.source(), PlaylistItem::Local(_)) {
        let title = item.title.to_lowercase();
        let mut words = title.split(|c: char| !c.is_alphanumeric());
        if words
            .clone()
            .any(|word| matches!(word, "concert" | "recital" | "концерт"))
        {
            return HistoryCategory::Concert;
        }
        if item.duration < 1200.0
            && words.any(|word| matches!(word, "img" | "dsc" | "vid" | "clip" | "клип"))
        {
            return HistoryCategory::Clip;
        }
    }
    match classify_title(&item.title) {
        VideoKind::Movie => HistoryCategory::Movie,
        VideoKind::Episode => HistoryCategory::Series,
        VideoKind::File => {
            let title = item.title.to_lowercase();
            if (3600.0..=18_000.0).contains(&item.duration)
                && media_formats::is_media(&item.path)
                && title.chars().any(char::is_alphabetic)
                && ![
                    "screen recording",
                    "screencast",
                    "trailer",
                    "запись экрана",
                    "трейлер",
                    "img_",
                    "dsc_",
                ]
                .iter()
                .any(|pattern| title.contains(pattern))
            {
                HistoryCategory::Movie
            } else {
                HistoryCategory::Other
            }
        }
    }
}

#[derive(Debug)]
pub struct WatchRow {
    pub item: HistoryItem,
    pub category: HistoryCategory,
    pub remote_id: Option<String>,
    pub series_id: Option<String>,
    pub device: Option<String>,
    pub preview_from: Option<f64>,
    pub resume_from: Option<f64>,
    pub hidden_from_continue: bool,
    pub next_episode: bool,
    pub group: Option<String>,
    pub recent: bool,
    series_key: Option<String>,
}

impl WatchRow {
    fn local(item: HistoryItem, entry: &FileEntry) -> Self {
        let category = category(&item, entry);
        let series_key = if category == HistoryCategory::Series {
            local_series(&item)
        } else {
            None
        };
        let resume_from = recents_shelf::is_resumable(&item.path, entry).then_some(entry.position);
        Self {
            item,
            category,
            series_key,
            remote_id: None,
            series_id: None,
            device: entry.view.device.clone(),
            preview_from: entry.preview_from,
            resume_from,
            hidden_from_continue: entry.view.hidden_from_continue,
            next_episode: false,
            group: None,
            recent: false,
        }
    }

    fn remote(candidate: &HistoryCandidate, hides: &RemoteDismissals, cutoff: i64) -> Option<Self> {
        let when = candidate.updated_at_unix;
        if !opaque(&candidate.id)
            || candidate.title.trim().is_empty()
            || when <= 0
            || when < cutoff
            || hides.history_hidden(&candidate.id, when)
            || !candidate.duration.is_finite()
            || candidate.duration < 0.0
            || !candidate.position.is_finite()
            || candidate.position < 0.0
        {
            return None;
        }
        let series = candidate.series_id.clone().filter(|id| opaque(id));
        let key = series.as_ref().unwrap_or(&candidate.id);
        let hidden = hides.shelf_hidden(key, when);
        let duration = candidate.duration;
        let position =
            if candidate.finished || candidate.next_episode || candidate.position >= duration {
                0.0
            } else {
                candidate.position
            };
        let path = format!("jellyfin:{}", candidate.id);
        let state = history_format::derive_state(&path, position, duration, candidate.finished);
        let label = if candidate.next_episode {
            "Next episode".to_owned()
        } else if candidate.finished {
            "Finished".to_owned()
        } else {
            state.label
        };
        let item = HistoryItem {
            path,
            title: candidate.title.clone(),
            location: "Jellyfin".to_owned(),
            position,
            duration,
            progress: state.percent,
            state_kind: state.kind,
            state_label: label,
            updated_at_unix: when,
            poster_path: None,
            poster_modified: None,
        };
        Some(Self {
            item,
            category: candidate.category,
            remote_id: Some(candidate.id.clone()),
            series_key: series.clone(),
            series_id: series,
            device: candidate
                .device
                .clone()
                .filter(|device| !device.trim().is_empty()),
            preview_from: candidate
                .preview_from
                .filter(|p| *p >= 0.0 && *p < position),
            resume_from: (position > 0.0).then_some(position),
            next_episode: candidate.next_episode,
            hidden_from_continue: hidden,
            group: None,
            recent: false,
        })
    }

    fn short(&self) -> bool {
        self.remote_id.is_none()
            && self.category != HistoryCategory::Series
            && if self.item.state_kind == HistoryStateKind::Finished {
                self.item.duration > 0.0 && self.item.duration < 60.0
            } else {
                self.item.position < 60.0
            }
            && self.preview_from.is_none()
    }
}

/// Input for both the Continue shelf and the timeline. Each remote occurrence
/// must come from the profile currently connected to the caller.
pub struct WatchFeed<'a> {
    pub history: &'a History,
    pub remote: &'a [HistoryCandidate],
    pub now: i64,
    pub utc_offset_seconds: i32,
    pub retention_days: i64,
}

impl WatchFeed<'_> {
    fn rows(&self, for_shelf: bool) -> Vec<WatchRow> {
        let cutoff = if self.retention_days > 0 {
            self.now
                .saturating_sub(self.retention_days.saturating_mul(86_400))
        } else {
            0
        };
        let mut rows: Vec<_> = self
            .history
            .files
            .iter()
            .filter(|(_, entry)| !entry.view.hidden_from_history)
            .map(|(path, entry)| {
                WatchRow::local(recents_shelf::presentation_item(path, entry), entry)
            })
            .collect();
        let local_count = rows.len();
        let mut verified = HashMap::new();
        for candidate in self.remote.iter().filter(|r| for_shelf || !r.next_episode) {
            let Some(mut row) =
                WatchRow::remote(candidate, &self.history.remote_dismissals, cutoff)
            else {
                continue;
            };
            if !candidate.next_episode && !candidate.equivalent_paths.is_empty() {
                // Claims from two distinct server items are ambiguous. Never
                // use them to choose a route or merge the local view.
                let id = candidate.id.as_str();
                row.group = Some(format!("copies:{id}"));
                for path in &candidate.equivalent_paths {
                    let claim = verified.entry(path.as_str()).or_insert(Some(id));
                    if *claim != Some(id) {
                        *claim = None;
                    }
                }
            }
            rows.push(row);
        }
        for row in &mut rows[..local_count] {
            if let Some(Some(id)) = verified.get(row.item.path.as_str())
                && matches!(row.item.source(), PlaylistItem::Local(path) if path.is_absolute())
            {
                row.group = Some(format!("copies:{id}"));
            }
        }
        rows.sort_by(|a, b| {
            b.item
                .updated_at_unix
                .cmp(&a.item.updated_at_unix)
                .then_with(|| b.next_episode.cmp(&a.next_episode))
                .then_with(|| a.item.path.cmp(&b.item.path))
        });
        rows
    }

    pub fn shelf(&self, limit: usize, mut available: impl FnMut(&str) -> bool) -> Vec<WatchRow> {
        let mut rows = self.rows(true);
        let mut series = HashSet::new();
        let mut copies = HashSet::new();
        rows.retain_mut(|row| {
            // Skip inaccessible routes, but do not resurrect an older copy
            // after the newest view was explicitly dismissed.
            if row.hidden_from_continue {
                if let Some(key) = row.group.take() {
                    copies.insert(key);
                }
                return false;
            }
            (row.remote_id.is_some() || available(&row.item.path))
                && row.group.take().is_none_or(|key| copies.insert(key))
                && row
                    .series_key
                    .as_ref()
                    .is_none_or(|key| series.insert(key.clone()))
        });
        // Home follows viewing time just like History. Progress determines
        // the action for an individual card, never its rank or visibility.
        rows.truncate(limit);
        for row in &mut rows {
            row.recent = !row.next_episode && row.resume_from.is_none();
        }
        rows
    }

    pub fn timeline(
        &self,
        search: &str,
        category: Option<HistoryCategory>,
        limit: usize,
    ) -> Timeline {
        self.build_timeline(search, category, limit, None)
    }

    /// The timeline of only the local views whose media `gone` says is missing, each
    /// on its own row.
    pub fn missing_timeline(
        &self,
        search: &str,
        category: Option<HistoryCategory>,
        limit: usize,
        gone: &dyn Fn(&str) -> bool,
    ) -> Timeline {
        self.build_timeline(search, category, limit, Some(gone))
    }

    fn build_timeline(
        &self,
        search: &str,
        category: Option<HistoryCategory>,
        limit: usize,
        gone: Option<&dyn Fn(&str) -> bool>,
    ) -> Timeline {
        let mut rows = self.rows(false);
        if let Some(gone) = gone {
            rows.retain(|row| row.remote_id.is_none() && gone(&row.item.path));
        }
        let filter =
            super::search::Filter::parse(search, category, self.now, self.utc_offset_seconds);
        // A local filename and a library title can describe the same proven
        // bytes. Either title finds the card, but view filters still apply to
        // each observation separately.
        let matched_copies: HashSet<_> = rows
            .iter()
            .filter(|row| row.group.is_some() && filter.matches_text(row))
            .filter_map(|row| row.group.clone())
            .collect();
        rows.retain(|row| {
            filter.matches_view(row)
                && (row
                    .group
                    .as_ref()
                    .is_some_and(|key| matched_copies.contains(key))
                    || filter.matches_text(row))
        });
        let mut rows = group_copies(rows);
        let mut limit = limit.min(rows.len());
        if limit > 0
            && let Some(key) = &rows[limit - 1].group
        {
            // A disclosure must expose all of its views, even across a page boundary.
            limit += rows[limit..]
                .iter()
                .take_while(|row| row.group.as_ref() == Some(key))
                .count();
        }
        let more = rows.len() > limit;
        rows.truncate(limit);
        if filter.text.is_empty() && gone.is_none() {
            group(&mut rows, self.utc_offset_seconds);
        }
        Timeline {
            rows,
            more,
            filters: filter.labels.join(" · "),
        }
    }
}

pub struct Timeline {
    pub rows: Vec<WatchRow>,
    pub more: bool,
    pub filters: String,
}

pub(super) fn day(time: i64, offset: i32) -> i64 {
    time.saturating_add(i64::from(offset)).div_euclid(86_400)
}

/// Group after filtering. A date or device filter can match just one event in
/// a card. Keep that event's own place, not a label from another source.
fn group_copies(rows: Vec<WatchRow>) -> Vec<WatchRow> {
    if rows.iter().all(|row| row.group.is_none()) {
        return rows;
    }
    let mut indices = HashMap::<String, usize>::new();
    let mut cards = Vec::<(WatchRow, Vec<WatchRow>)>::new();
    for row in rows {
        if let Some(key) = &row.group {
            if let Some(&index) = indices.get(key) {
                cards[index].1.push(row);
                continue;
            }
            indices.insert(key.clone(), cards.len());
        }
        cards.push((row, Vec::new()));
    }
    cards
        .into_iter()
        .flat_map(|(mut lead, others)| {
            if others.is_empty() {
                lead.group = None;
            }
            std::iter::once(lead).chain(others)
        })
        .collect()
}

/// Collapse only consecutive views in the same local day. Keep every member
/// in the response, in order, so a disclosure can render full controls.
fn group(rows: &mut [WatchRow], offset: i32) {
    let mut first = 0;
    while first < rows.len() {
        let lead = &rows[first];
        let mut end = first + 1;
        let stamp = lead.item.updated_at_unix;
        let short = lead.short();
        if lead.group.is_none() && (short || lead.series_key.is_some()) {
            let window = if short { 300 } else { 3 * 3600 };
            while end < rows.len() {
                let next = &rows[end];
                let timestamp = next.item.updated_at_unix;
                if next.group.is_some()
                    || day(stamp, offset) != day(timestamp, offset)
                    || rows[end - 1].item.updated_at_unix.saturating_sub(timestamp) > window
                    || (short && !next.short())
                    || (!short && lead.series_key != next.series_key)
                {
                    break;
                }
                end += 1;
            }
            if end - first > 1 {
                let prefix = if short { "short" } else { "series" };
                let key = format!("{prefix}:{stamp}:{first}");
                for row in &mut rows[first..end] {
                    row.group = Some(key.clone());
                }
            }
        }
        first = end;
    }
}
