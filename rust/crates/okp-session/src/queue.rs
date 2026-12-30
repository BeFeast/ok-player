//! Presentation of the shared playlist for an Up Next panel.

use okp_core::playlist::PlaylistItem;
use serde::{Deserialize, Serialize};

use crate::protocol::{MediaSource, RepeatMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueRowState {
    Current,
    Next,
    Behind,
    Upcoming,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueRow {
    pub index: usize,
    pub source: MediaSource,
    pub title: String,
    pub state: QueueRowState,
    pub can_play_next: bool,
    /// Why the row cannot play. `title` says the same when the title is not known or is hidden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

const fn default_auto_advance() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueView {
    pub rows: Vec<QueueRow>,
    pub current_index: Option<usize>,
    pub heading: Option<String>,
    pub scanning: bool,
    #[serde(default)]
    pub repeat: RepeatMode,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default = "default_auto_advance")]
    pub auto_advance: bool,
    #[serde(default)]
    pub can_save_playlist: bool,
}

impl Default for QueueView {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            current_index: None,
            heading: None,
            scanning: false,
            repeat: RepeatMode::Off,
            shuffle: false,
            auto_advance: true,
            can_save_playlist: false,
        }
    }
}

impl QueueRow {
    /// Why the row cannot play, when its title does not say so already.
    #[must_use]
    pub fn reason_beside_title(&self) -> Option<&str> {
        self.unavailable_reason
            .as_deref()
            .filter(|reason| *reason != self.title)
    }
}

impl QueueView {
    /// Project identity order, retaining the indices accepted by playlist commands.
    /// The caller resolves the current source and the playlist's next play target.
    pub fn project(
        items: &[PlaylistItem],
        current_index: Option<usize>,
        next_index: Option<usize>,
        media_title: Option<&str>,
        scanning: bool,
    ) -> Self {
        let current_index = current_index.filter(|index| *index < items.len());
        let rows: Vec<QueueRow> = items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let is_current = current_index == Some(index);
                let state = if is_current {
                    QueueRowState::Current
                } else if current_index.is_some() && next_index == Some(index) {
                    QueueRowState::Next
                } else if current_index.is_some_and(|current| index < current) {
                    QueueRowState::Behind
                } else {
                    QueueRowState::Upcoming
                };
                let title = media_title
                    .filter(|title| is_current && !title.is_empty())
                    .map_or_else(|| item.display_name(), str::to_owned);
                QueueRow {
                    index,
                    unavailable_reason: None,
                    source: MediaSource::from_item(item),
                    title,
                    state,
                    can_play_next: current_index
                        .is_some_and(|current| index != current && index != current + 1),
                }
            })
            .collect();
        let heading = (items.len() > 1).then(|| {
            let current_folder = current_index.and_then(|index| match &items[index] {
                PlaylistItem::Local(path) => path.parent(),
                PlaylistItem::Url(_) => None,
            });
            let from_folder = current_folder.is_some_and(|folder| {
                items.iter().all(
                    |item| matches!(item, PlaylistItem::Local(path) if path.parent() == Some(folder)),
                )
            });
            let label = if from_folder { "FROM THIS FOLDER" } else { "QUEUE" };
            format!("{label} · {}", items.len())
        });
        let can_save_playlist = okp_core::m3u::can_save(items);
        Self {
            rows,
            current_index,
            heading,
            scanning,
            repeat: RepeatMode::Off,
            shuffle: false,
            auto_advance: true,
            can_save_playlist,
        }
    }

    #[must_use]
    pub fn with_modes(mut self, repeat: RepeatMode, shuffle: bool, auto_advance: bool) -> Self {
        self.repeat = repeat;
        self.shuffle = shuffle;
        self.auto_advance = auto_advance;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_queue_can_play_but_cannot_export_temporary_jellyfin_streams() {
        let items = [
            PlaylistItem::Local("song.flac".into()),
            PlaylistItem::Url("okpjellyfin://temporary/Jellyfin.mkv".into()),
        ];
        let queue = QueueView::project(&items, Some(0), Some(1), None, false);
        assert!(!queue.can_save_playlist);
        assert_eq!(queue.rows.len(), 2);
        assert_eq!(queue.rows[1].state, QueueRowState::Next);
        assert!(QueueView::project(&items[..1], Some(0), None, None, false).can_save_playlist);
    }

    #[test]
    fn queue_projects_identity_order_and_the_supplied_next_target() {
        let items =
            ["one.mp4", "two.mp4", "three.mp4"].map(|path| PlaylistItem::Local(path.into()));
        let view = QueueView::project(&items, Some(1), Some(0), Some("Episode Two"), false);
        assert_eq!(view.heading.as_deref(), Some("FROM THIS FOLDER · 3"));
        assert_eq!(view.current_index, Some(1));
        assert_eq!(
            view.rows.iter().map(|row| row.state).collect::<Vec<_>>(),
            [
                QueueRowState::Next,
                QueueRowState::Current,
                QueueRowState::Upcoming,
            ]
        );
        assert_eq!(view.rows[1].title, "Episode Two");
        assert!(view.rows[0].can_play_next);
        assert!(!view.rows[1].can_play_next);
        assert!(!view.rows[2].can_play_next);
        assert_eq!(view.rows[0].index, 0);
    }

    #[test]
    fn a_stream_with_local_additions_has_a_queue_heading() {
        let items = [
            PlaylistItem::Url("http://example.com/stream.mp4".into()),
            PlaylistItem::Local("extra.mp4".into()),
        ];
        let view = QueueView::project(&items, Some(0), Some(1), None, false);
        assert_eq!(view.heading.as_deref(), Some("QUEUE · 2"));
        assert_eq!(view.rows[1].state, QueueRowState::Next);
    }

    #[test]
    fn single_item_is_pinned_without_a_folder_heading_or_next_badge() {
        let items = [PlaylistItem::Local("single.mp4".into())];
        let view = QueueView::project(&items, Some(0), Some(0), Some(""), true);
        assert_eq!(view.heading, None);
        assert!(view.scanning);
        assert_eq!(view.rows[0].state, QueueRowState::Current);
        assert_eq!(view.rows[0].title, "single.mp4");
    }
}
