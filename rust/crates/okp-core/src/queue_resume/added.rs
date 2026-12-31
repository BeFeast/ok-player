//! What waits for Play beside a saved queue that this launch could not show (#1827).
//!
//! The queue stands in a file on a drive that is away, or its film is hidden. Its document stays as it
//! is, and what the viewer has added meanwhile is kept here. The next launch that can show the queue
//! puts these rows into it, and one that has no queue shows them alone. No other version reads this.
use super::{
    Document, Entry, MAX_BYTES, MAX_ENTRIES, ResumeQueue, Slot, contains_source, decode_document,
    read_bytes, waiting_with,
};
use crate::parent_steps;
use crate::playlist::{Playlist, PlaylistItem};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

const FILE: &str = "queue-resume-added.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Added<'a> {
    queue: Document<'a>,
    /// The rows that are films of Play Next and have not played.
    waiting: Vec<usize>,
}

impl ResumeQueue {
    /// Write these rows beside the saved queue. Asks no disk for the files.
    pub fn save_added(&self, config_dir: &Path) -> io::Result<()> {
        let queue = if cfg!(windows) {
            Cow::Borrowed(self)
        } else {
            self.without_parent_steps(parent_steps::wait(cfg!(test)), parent_steps::folder)
        };
        queue.check(Slot::YouTube)?;
        let bytes = serde_json::to_vec(&Added {
            queue: queue.document(None),
            waiting: queue.play_next_rows(),
        })?;
        if bytes.len() > MAX_BYTES {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        fs::create_dir_all(config_dir)?;
        let mut staged = tempfile::NamedTempFile::new_in(config_dir)?;
        staged.write_all(&bytes)?;
        staged.as_file().sync_all()?;
        staged.persist(config_dir.join(FILE))?;
        Ok(())
    }

    /// What the last launches have left there. None also when it is none of this player.
    pub fn saved_added(config_dir: &Path) -> Option<Self> {
        let path = config_dir.join(FILE);
        let found = fs::symlink_metadata(&path).ok()?;
        if !found.is_file() || found.len() > MAX_BYTES as u64 {
            return None;
        }
        let bytes = fs::read(&path).ok()?;
        let added = serde_json::from_slice::<Added>(&bytes).ok()?;
        let (queue, _) = decode_document(added.queue)?;
        queue.check(Slot::YouTube).ok()?;
        Some(queue.with_play_next(&added.waiting))
    }

    /// These rows in the queue as Play Next puts them there: behind what is in front, or before the
    /// films of Play Next that are. `for_play`: the queue waits for Play. One that opens by itself goes
    /// on where it was. A film that waits in both stands there once. None when it would be too long.
    #[must_use]
    pub fn with_added(&self, added: &Self) -> Option<Self> {
        self.joined(added, true)
    }

    /// The same for a queue that opens by itself.
    #[must_use]
    pub fn with_added_behind(&self, added: &Self) -> Option<Self> {
        self.joined(added, false)
    }

    fn joined(&self, added: &Self, for_play: bool) -> Option<Self> {
        let waits = |entry: &Entry| matches!(entry, Entry::Jellyfin(film) if film.waits);
        let ahead = for_play && self.entries.get(self.index).is_some_and(waits);
        let again = |entry: &Entry| {
            waits(entry)
                && added.entries.iter().any(|new| {
                    waits(new)
                        && new.jellyfin_ref().map(|it| it.item)
                            == entry.jellyfin_ref().map(|it| it.item)
                })
        };
        // They stand there already: the joined queue was written, and this file had not gone yet. The
        // marks of the films may be lost. Rows elsewhere are the viewer's own.
        let front = self.index.checked_sub(added.index).filter(|_| for_play);
        let there = front.into_iter().chain([self.index + 1]);
        if let Some(first) = there.into_iter().find(|row| self.has_at(*row, added)) {
            let mut queue = self.clone();
            queue.entries[first..first + added.entries.len()].clone_from_slice(&added.entries);
            return Some(queue);
        }
        let rows = self.entries.iter().enumerate();
        let stays: Vec<bool> = rows
            .map(|(row, entry)| !again(entry) || row == self.index && !ahead)
            .collect();
        let after = |row: usize| stays[..row].iter().filter(|stays| **stays).count();
        let new = added.entries.len();
        let at = after(self.index) + usize::from(!ahead);
        let moved = |row: usize| after(row) + if after(row) >= at { new } else { 0 };
        let mut queue = self.clone();
        let mut stay = stays.iter();
        queue.entries.retain(|_| stay.next() == Some(&true));
        if queue.entries.len() + new > MAX_ENTRIES {
            return None;
        }
        queue.entries.splice(at..at, added.entries.iter().cloned());
        if let Some(playback) = &mut queue.playback
            && !playback.order.is_empty()
        {
            let mut order = Vec::with_capacity(queue.entries.len());
            for row in &playback.order {
                let current = *row == self.index;
                if current && ahead {
                    order.extend(at..at + new);
                }
                if stays[*row] {
                    order.push(moved(*row));
                }
                if current && !ahead {
                    order.extend(at..at + new);
                }
            }
            playback.order = order;
        }
        if ahead {
            (queue.index, queue.position) = (at + added.index, added.position);
        } else {
            queue.index = after(self.index);
        }
        // An older document of files alone says nothing of how it plays.
        if queue.playback.is_none() {
            queue.playback.clone_from(&added.playback);
            if let Some(playback) = &mut queue.playback {
                playback.order.clear();
            }
        }
        Some(queue)
    }

    /// Whether these rows stand here from `row` on, whatever is known of their films.
    fn has_at(&self, row: usize, added: &Self) -> bool {
        let same = |(one, other): (&Entry, &Entry)| match (one.jellyfin_ref(), other.jellyfin_ref())
        {
            (Some(one), Some(other)) => one == other,
            _ => one == other,
        };
        let rows = self.entries.get(row..row + added.entries.len());
        rows.is_some_and(|rows| rows.iter().zip(&added.entries).all(same))
    }

    /// Whether a row is this source.
    #[must_use]
    pub fn contains(&self, source: &PlaylistItem) -> bool {
        self.entries.iter().any(|entry| is_source(entry, source))
    }

    /// The queue without the rows of this source. None when nothing is left. The next one is in front
    /// then, from its start.
    #[must_use]
    pub fn without_source(mut self, source: &PlaylistItem) -> Option<Self> {
        while let Some(row) = self
            .entries
            .iter()
            .position(|entry| is_source(entry, source))
        {
            self.entries.remove(row);
            if let Some(playback) = &mut self.playback {
                playback.order.retain(|it| *it != row);
                for it in &mut playback.order {
                    *it -= usize::from(*it > row);
                }
            }
            if row == self.index {
                self.position = 0.0;
            }
            self.index -= usize::from(row < self.index);
        }
        self.index = self.index.min(self.entries.len().checked_sub(1)?);
        Some(self)
    }
}

fn is_source(entry: &Entry, source: &PlaylistItem) -> bool {
    if let Entry::Jellyfin(film) = entry {
        let PlaylistItem::Url(url) = source else {
            return false;
        };
        return crate::jellyfin::resume_pin(url)
            .is_some_and(|(_, item, _)| item == film.jellyfin.item);
    }
    let Some(item) = entry.clone().into_item() else {
        return false;
    };
    let mut list = Playlist::default();
    list.reset(vec![item.clone()], &item);
    contains_source(&list, source)
}

/// Whether the saved queue has this source. Asks only the disk of the document.
pub fn has_source(config_dir: &Path, slot: Slot, source: &PlaylistItem) -> bool {
    let stored = waiting_with(config_dir, slot, 0).ok().flatten();
    let bytes = stored.and_then(|it| read_bytes(it.0, &it.1).ok().flatten());
    bytes
        .and_then(|bytes| super::decode(&bytes))
        .is_some_and(|(queue, _)| queue.contains(source))
}

pub fn forget_added(config_dir: &Path) -> io::Result<()> {
    match fs::remove_file(config_dir.join(FILE)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(super) fn is_there(config_dir: &Path) -> bool {
    config_dir.join(FILE).exists()
}

#[cfg(test)]
mod tests {
    use super::super::{JellyfinEntry, JellyfinRef, Playback, RepeatMode};
    use super::*;
    use crate::media_lanes::MediaLane;
    use uuid::Uuid;

    fn film(item: u128, waits: bool) -> Entry {
        Entry::Jellyfin(JellyfinEntry {
            jellyfin: JellyfinRef {
                profile: "a".repeat(64),
                item: Uuid::from_u128(item),
                edition: "e".repeat(64),
            },
            waits,
        })
    }

    fn file(name: &str) -> Entry {
        Entry::Local(format!("/media/{name}.mkv").into())
    }

    fn queue(entries: Vec<Entry>, index: usize, order: &[usize]) -> ResumeQueue {
        ResumeQueue {
            entries,
            index,
            position: 40.0,
            playback: Some(Playback {
                repeat: RepeatMode::Off,
                auto_advance: true,
                order: order.to_vec(),
                lane: MediaLane::Video,
            }),
        }
    }

    fn added() -> ResumeQueue {
        let mut added = queue(vec![film(1, true), film(2, true)], 0, &[]);
        added.position = 7.0;
        added
    }

    /// The rows in the order in which they play, from the front.
    fn plays(queue: &ResumeQueue) -> Vec<Entry> {
        let order = queue.playback.as_ref().unwrap().order.clone();
        let order = if order.is_empty() {
            (0..queue.entries.len()).collect()
        } else {
            assert!(queue.check(Slot::YouTube).is_ok(), "{order:?}");
            order
        };
        let front = order.iter().position(|row| *row == queue.index).unwrap();
        let rows = order[front..].iter();
        rows.map(|row| queue.entries[*row].clone()).collect()
    }

    #[test]
    fn added_films_come_next_in_the_queue_that_was_kept() {
        let (one, two) = (film(1, true), film(2, true));
        for order in [&[][..], &[2, 1, 0]] {
            // A file is in front. They go behind it, whether it opens by itself or not.
            let kept = queue(vec![file("a"), file("b"), file("c")], 1, order);
            let last = if order.is_empty() { "c" } else { "a" };
            for joined in [kept.with_added(&added()), kept.with_added_behind(&added())] {
                let joined = joined.unwrap();
                let rows = [file("b"), one.clone(), two.clone(), file(last)];
                assert_eq!(plays(&joined), rows, "{order:?}");
                assert_eq!(joined.position, 40.0);
            }
            // A film of Play Next is, and one of them is added again.
            let kept = queue(vec![file("a"), film(3, true), film(2, true)], 1, order);
            let joined = kept.with_added(&added()).unwrap();
            assert_eq!(
                plays(&joined)[..3],
                [one.clone(), two.clone(), film(3, true)]
            );
            assert_eq!((joined.entries.len(), joined.position), (4, 7.0));
            // The one in front is added again.
            let kept = queue(vec![film(1, true), file("b"), file("c")], 0, order);
            let joined = kept.with_added(&added()).unwrap();
            assert_eq!(plays(&joined)[..2], [one.clone(), two.clone()]);
            assert_eq!(joined.entries.len(), 4);
        }
        // The joined queue was written without its marks, and what was beside it is still there. A row
        // that the viewer has put there twice stays twice.
        let own = film(3, false);
        let bare = |kept: ResumeQueue| {
            let mut kept = kept;
            for entry in &mut kept.entries {
                if let Entry::Jellyfin(film) = entry {
                    film.waits = false;
                }
            }
            kept
        };
        for front in [file("a"), film(4, true)] {
            for for_play in [false, true] {
                let kept = queue(vec![front.clone(), own.clone(), own.clone()], 0, &[]);
                let join = |kept: &ResumeQueue| {
                    if for_play {
                        kept.with_added(&added())
                    } else {
                        kept.with_added_behind(&added())
                    }
                };
                let once = join(&kept).unwrap();
                assert_eq!(once.entries.len(), 5);
                let again = join(&bare(once.clone())).unwrap();
                assert_eq!(again.entries.len(), 5, "{for_play}");
                assert_eq!((again.index, &again.position), (once.index, &once.position));
                let waiting = again.play_next_rows();
                assert_eq!(waiting.len(), 2, "{for_play}");
            }
        }
        // A film that has played, or comes from an ordinary queue, is another row.
        let kept = queue(vec![file("a"), film(1, false)], 0, &[]);
        assert_eq!(kept.with_added(&added()).unwrap().entries.len(), 4);
        let long = queue(vec![file("a"); MAX_ENTRIES - 1], 0, &[]);
        assert_eq!(long.with_added(&added()), None);
    }

    #[test]
    fn added_films_are_written_beside_the_queue_and_read_again() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(ResumeQueue::saved_added(dir.path()), None);
        let queue = queue(vec![film(1, true), file("b"), film(2, false)], 0, &[]);
        queue.save_added(dir.path()).unwrap();
        assert_eq!(ResumeQueue::saved_added(dir.path()), Some(queue));
        assert!(super::super::latest(dir.path()).is_none(), "it is no queue");
        assert!(super::super::may_have_pending_queue(dir.path()));
        forget_added(dir.path()).unwrap();
        assert!(!is_there(dir.path()));
        forget_added(dir.path()).unwrap();
        for broken in ["", "{}", "[]"] {
            fs::write(dir.path().join(FILE), broken).unwrap();
            assert_eq!(ResumeQueue::saved_added(dir.path()), None);
        }
    }

    #[test]
    fn a_source_is_found_and_taken_out() {
        let gone = PlaylistItem::Local("/media/b.mkv".into());
        let kept = queue(vec![file("a"), file("b"), file("c")], 1, &[2, 1, 0]);
        assert!(kept.contains(&gone));
        let left = kept.without_source(&gone).unwrap();
        assert_eq!(plays(&left), [file("c"), file("a")]);
        assert_eq!(left.position, 0.0);
        assert!(!left.contains(&gone));
        assert_eq!(queue(vec![file("b")], 0, &[]).without_source(&gone), None);
        let behind = queue(vec![file("b"), file("c")], 1, &[]);
        let behind = behind.without_source(&gone).unwrap();
        assert_eq!((behind.index, behind.position), (0, 40.0));
    }
}
