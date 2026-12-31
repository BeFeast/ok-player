//! What the viewer adds while Jellyfin prepares a replacement queue.
use super::*;

pub(super) struct IncomingQueue {
    pub(super) choice: Choice,
    lane: MediaLane,
    added: Vec<Addition>,
}

struct Addition {
    items: Vec<PlaylistItem>,
    private: bool,
    /// Only an album with no Music queue yet depends on the open succeeding.
    waiting_album: Option<String>,
}

impl IncomingQueue {
    pub(super) fn replace(
        incoming: &mut Option<Self>,
        choice: Choice,
        lane: MediaLane,
        private: bool,
    ) -> Option<String> {
        let mut next = Self::new(choice, lane);
        let warning = incoming.take().and_then(|mut previous| {
            if lane == MediaLane::Music {
                // These additions only exist here. Others were already queued in a lane.
                (next.added, previous.added) = previous.added.into_iter().partition(|addition| {
                    addition.waiting_album.is_some() && (!addition.private || private)
                });
            }
            previous.waiting_failure(private)
        });
        *incoming = Some(next);
        warning
    }

    fn new(choice: Choice, lane: MediaLane) -> Self {
        Self {
            choice,
            lane,
            added: Vec::new(),
        }
    }

    fn remember(&mut self, addition: Addition, mode: QueueInsertMode) {
        match mode {
            QueueInsertMode::Append => self.added.push(addition),
            QueueInsertMode::PlayNext => self.added.insert(0, addition),
        }
    }

    pub(super) fn failure(&self, reason: &str, private: bool) -> String {
        match self.waiting_failure(private) {
            Some(warning) => format!("{reason} {warning}"),
            None => reason.to_owned(),
        }
    }

    fn waiting_failure(&self, private: bool) -> Option<String> {
        let names = self
            .added
            .iter()
            .filter_map(|addition| {
                let name = addition.waiting_album.as_deref()?;
                if addition.private && !private || addition.items.iter().any(withdrawn) {
                    Some("an album")
                } else {
                    Some(name)
                }
            })
            .collect::<Vec<_>>();
        (!names.is_empty()).then(|| format!("Could not queue {}.", names.join(", ")))
    }
}

fn withdrawn(item: &PlaylistItem) -> bool {
    matches!(item, PlaylistItem::Url(url) if okp_core::jellyfin::is_withdrawn_song(url))
}

impl LibrarySurface {
    pub(super) fn forget_songs(&self, gone: impl Fn(&str) -> bool) {
        if let Some(open) = self.incoming.borrow_mut().as_mut() {
            open.added.retain(|addition| {
                !addition
                    .items
                    .iter()
                    .any(|item| matches!(item, PlaylistItem::Url(url) if gone(url)))
            });
        }
    }

    pub(super) fn settled(&self, choice: Choice) -> Option<IncomingQueue> {
        self.incoming
            .borrow_mut()
            .take_if(|open| open.choice == choice)
    }

    /// The viewer took these rows out of the queue in front: they do not follow the next one.
    pub(crate) fn forget_rows(&self, gone: impl Fn(&PlaylistItem) -> bool) {
        if let Some(open) = self.incoming.borrow_mut().as_mut() {
            for addition in &mut open.added {
                addition.items.retain(|item| !gone(item));
            }
            open.added.retain(|addition| !addition.items.is_empty());
        }
    }

    /// A move can split a batch, even an album. Keep each row's privacy flag with it.
    /// Albums waiting for their first queue have no visible rows to move.
    pub(crate) fn remember_order(&self, state: &PlayerState) {
        let mut incoming = self.incoming.borrow_mut();
        let Some(open) = incoming.as_mut().filter(|open| {
            state.last_choice.is_last(open.choice) && open.lane == state.lanes.active()
        }) else {
            return;
        };
        if open.added.is_empty() {
            return;
        }
        let positions: std::collections::HashMap<_, _> = state
            .playlist
            .list()
            .items()
            .iter()
            .enumerate()
            .map(|(index, item)| (item, index))
            .collect();
        let mut rows = Vec::new();
        for addition in std::mem::take(&mut open.added) {
            if addition.waiting_album.is_some() {
                rows.push(addition);
            } else {
                rows.extend(addition.items.into_iter().map(|item| Addition {
                    items: vec![item],
                    private: addition.private,
                    waiting_album: None,
                }));
            }
        }
        rows.sort_by_key(|row| {
            row.items
                .first()
                .and_then(|item| positions.get(item))
                .copied()
                .unwrap_or(usize::MAX)
        });
        open.added = rows;
    }

    /// Read back the `count` rows that were accepted, after deduplication and URL normalization,
    /// and those of `asked` that had been in the queue: the viewer was told that they are.
    pub(crate) fn remember_queued(
        &self,
        state: &PlayerState,
        asked: &[PlaylistItem],
        count: usize,
        mode: QueueInsertMode,
    ) {
        let mut incoming = self.incoming.borrow_mut();
        let Some(open) = incoming.as_mut().filter(|open| {
            state.last_choice.is_last(open.choice) && open.lane == state.lanes.active()
        }) else {
            return;
        };
        let list = state.playlist.list();
        let start = match mode {
            QueueInsertMode::Append => list.len() - count,
            QueueInsertMode::PlayNext => list
                .current_index()
                .map_or((list.len() - count).min(1), |index| index + 1),
        };
        let accepted = start..start + count;
        let rows = list.items().iter().enumerate();
        let items: Vec<_> = rows
            .filter(|(index, item)| {
                accepted.contains(index)
                    || list.current_index() != Some(*index) && asked.contains(item)
            })
            .map(|(_, item)| item.clone())
            .collect();
        if items.is_empty() {
            return;
        }
        open.remember(
            Addition {
                items,
                private: state.private_session,
                waiting_album: None,
            },
            mode,
        );
    }

    /// Build the replacement before the engine opens it. A refused start restores the old
    /// queue with its own additions. An outgoing lane keeps its rows when it is parked.
    pub(crate) fn fill_queue(
        &self,
        state: &PlayerState,
        lane: MediaLane,
        queue: &mut SessionPlaylist,
    ) {
        let incoming = self.incoming.borrow();
        let Some(open) = incoming
            .as_ref()
            .filter(|open| state.last_choice.is_last(open.choice) && open.lane == lane)
        else {
            return;
        };
        let current = queue.list().current().cloned();
        for addition in &open.added {
            if addition.private && !(state.private_session || state.opening_from_private) {
                continue;
            }
            let items: Vec<_> = addition
                .items
                .iter()
                .filter(|item| !withdrawn(item))
                .cloned()
                .collect();
            if matches!(items.first(), Some(PlaylistItem::Url(url)) if okp_core::jellyfin::is_direct_play(url))
            {
                queue.queue_direct_play_items(items, current.as_ref());
            } else {
                for item in &items {
                    if let PlaylistItem::Url(url) = item
                        && let Some(title) = state.playlist.entry_title(item)
                    {
                        queue.set_url_title(url.clone(), title);
                    }
                }
                queue.queue(items, QueueInsertMode::Append, current.as_ref());
            }
        }
    }

    pub(crate) fn append_album(&self, items: Vec<PlaylistItem>, title: &str) {
        let private = self.state.borrow().private_session;
        self.add_album(items, private, self.click_on_up_next(), title);
    }

    pub(super) fn add_album(
        &self,
        items: Vec<PlaylistItem>,
        private: bool,
        clicked: Choice,
        title: &str,
    ) {
        let outcome = crate::music_lane::append_album(&self.state, items.clone());
        let waiting = outcome == QueueOutcome::NothingLoaded;
        let over = private && !self.state.borrow().private_session;
        let remembered = {
            let mut incoming = self.incoming.borrow_mut();
            let open = incoming.as_mut().filter(|open| {
                open.lane == MediaLane::Music
                    && self.is_last(open.choice)
                    && clicked > open.choice
                    && outcome != QueueOutcome::NothingQueueable
                    && !(waiting && over)
            });
            if let Some(open) = open {
                open.remember(
                    Addition {
                        items,
                        private,
                        waiting_album: waiting.then(|| title.to_owned()),
                    },
                    QueueInsertMode::Append,
                );
                true
            } else {
                false
            }
        };
        let message = match outcome {
            QueueOutcome::Queued(_) => "Added album to Up Next",
            QueueOutcome::NothingLoaded if remembered => "Added album to Up Next",
            QueueOutcome::AlreadyQueued => "Already in Up Next",
            QueueOutcome::NothingLoaded => "Play a song before adding an album to Up Next",
            QueueOutcome::NothingQueueable => "Could not add this album.",
        };
        self.show_toast(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_core::last_choice::LastChoice;

    #[test]
    fn up_next_added_before_the_first_album_opens_survives_a_new_album_choice() {
        let mut choices = LastChoice::default();
        let mut incoming = Some(IncomingQueue::new(choices.make(), MediaLane::Music));
        let track = PlaylistItem::Local("extra.flac".into());
        incoming.as_mut().unwrap().remember(
            Addition {
                items: vec![track.clone()],
                private: false,
                waiting_album: Some("Extra".to_owned()),
            },
            QueueInsertMode::Append,
        );

        let replacement = choices.make();
        assert_eq!(
            IncomingQueue::replace(&mut incoming, replacement, MediaLane::Music, false),
            None
        );
        let opening = incoming.as_ref().unwrap();
        assert_eq!(opening.choice, replacement);
        assert_eq!(opening.added.len(), 1);
        assert_eq!(opening.added[0].items, [track]);

        let film = choices.make();
        assert_eq!(
            IncomingQueue::replace(&mut incoming, film, MediaLane::Video, false).as_deref(),
            Some("Could not queue Extra.")
        );
        assert!(incoming.unwrap().added.is_empty());
    }
}
