//! Search terms become explicit filters and any unrecognised words stay text.
use super::catalog::{HistoryCategory, WatchRow, day};
use crate::playlist::PlaylistItem;

#[derive(Clone, Copy)]
enum Source {
    Local,
    Jellyfin,
    Youtube,
}

pub(super) struct Filter {
    pub(super) text: String,
    pub(super) labels: Vec<&'static str>,
    source: Option<Source>,
    category: Option<HistoryCategory>,
    day: Option<i64>,
    offset: i32,
    device: Option<&'static str>,
}

impl Filter {
    pub(super) fn parse(
        search: &str,
        category: Option<HistoryCategory>,
        now: i64,
        offset: i32,
    ) -> Self {
        let mut filter = Self {
            text: String::new(),
            labels: Vec::new(),
            source: None,
            category,
            day: None,
            offset,
            device: None,
        };
        let mut text = Vec::new();
        let lower = search.to_lowercase();
        let today = day(now, offset);
        for word in lower.split_whitespace() {
            let token = match word {
                "today" | "сегодня" => {
                    filter.day = Some(today);
                    "Today"
                }
                "yesterday" | "вчера" => {
                    filter.day = Some(today - 1);
                    "Yesterday"
                }
                "на" | "on" | "from" | "in" | "из" | "с" | "в" => {
                    text.push(word);
                    continue;
                }
                "тв" | "tv" | "телевизор" | "телевизоре" | "телевизора" =>
                {
                    filter.device = Some("tv");
                    "TV"
                }
                "mac" | "маке" | "мак" => {
                    filter.device = Some("mac");
                    "Mac"
                }
                "local" | "files" | "файл" | "файлы" | "локальные" => {
                    filter.source = Some(Source::Local);
                    "Local"
                }
                "jellyfin" => {
                    filter.source = Some(Source::Jellyfin);
                    "Jellyfin"
                }
                "source:youtube" => {
                    filter.source = Some(Source::Youtube);
                    "YouTube"
                }
                "youtube" | "ютуб" | "ютубе" => {
                    filter.category = Some(HistoryCategory::Youtube);
                    "YouTube"
                }
                "movie" | "movies" | "film" | "films" | "фильм" | "фильмы" => {
                    filter.category = Some(HistoryCategory::Movie);
                    "Movies"
                }
                "series" | "shows" | "сериал" | "сериалы" => {
                    filter.category = Some(HistoryCategory::Series);
                    "Series"
                }
                "clip" | "clips" | "клип" | "клипы" | "клипов" => {
                    filter.category = Some(HistoryCategory::Clip);
                    "Clips"
                }
                "concert" | "concerts" | "концерт" | "концерты" | "концертов" =>
                {
                    filter.category = Some(HistoryCategory::Concert);
                    "Concerts"
                }
                _ => {
                    text.push(word);
                    continue;
                }
            };
            if matches!(
                text.last(),
                Some(&("на" | "on" | "from" | "in" | "из" | "с" | "в"))
            ) {
                text.pop();
            }
            if !filter.labels.contains(&token) {
                filter.labels.push(token);
            }
        }
        filter.text = text.join(" ");
        filter
    }

    pub(super) fn matches_view(&self, row: &WatchRow) -> bool {
        if self.category.is_some_and(|kind| kind != row.category)
            || self
                .day
                .is_some_and(|target| day(row.item.updated_at_unix, self.offset) != target)
            || self.device.is_some_and(|target| {
                row.device
                    .as_ref()
                    .is_none_or(|name| !name.to_lowercase().contains(target))
            })
        {
            return false;
        }
        match self.source {
            Some(Source::Local)
                if row.remote_id.is_some()
                    || !matches!(row.item.source(), PlaylistItem::Local(_)) =>
            {
                return false;
            }
            Some(Source::Jellyfin) if row.remote_id.is_none() => return false,
            Some(Source::Youtube) if !crate::youtube_open::is_youtube_url(&row.item.path) => {
                return false;
            }
            _ => {}
        }
        true
    }

    pub(super) fn matches_text(&self, row: &WatchRow) -> bool {
        self.text.is_empty()
            || row.item.title.to_lowercase().contains(&self.text)
            || row.item.location.to_lowercase().contains(&self.text)
            || (row.remote_id.is_none() && row.item.path.to_lowercase().contains(&self.text))
            || row
                .device
                .as_ref()
                .is_some_and(|name| name.to_lowercase().contains(&self.text))
    }
}
