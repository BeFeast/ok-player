//! Which films of a saved queue the viewer added with Play Next and has not seen yet (#1827).
//!
//! They go on waiting when another film is opened or the queue is closed, also after a restart. That is
//! kept beside the document and not in it: an earlier version refuses a document with a field it does
//! not know, and the whole queue would be lost with it. Here are only places and item IDs, both of which
//! the document has too.
use super::{Entry, MAX_BYTES, ResumeQueue};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use uuid::Uuid;

const FILE: &str = "queue-resume-play-next.json";

/// Places are counted among the films only: a file that goes to the Trash moves none of them.
#[derive(Serialize, Deserialize)]
struct Films {
    films: usize,
    waiting: Vec<(usize, Uuid)>,
}

impl ResumeQueue {
    /// The rows at these places of the queue are films of Play Next that have not played.
    #[must_use]
    pub fn with_play_next(mut self, rows: &[usize]) -> Self {
        for row in rows {
            if let Some(Entry::Jellyfin(film)) = self.entries.get_mut(*row) {
                film.waits = true;
            }
        }
        self
    }

    /// The places of the films of Play Next that have not played.
    pub fn play_next_rows(&self) -> Vec<usize> {
        let rows = self.entries.iter().enumerate();
        rows.filter(|(_, entry)| matches!(entry, Entry::Jellyfin(film) if film.waits))
            .map(|(row, _)| row)
            .collect()
    }

    /// Write beside the saved queue which of its films wait. Without any, the file goes.
    pub fn save_play_next(&self, config_dir: &Path) -> io::Result<()> {
        let films = self.entries.iter().filter_map(|entry| match entry {
            Entry::Jellyfin(film) => Some(film),
            _ => None,
        });
        let of = Films {
            films: films.clone().count(),
            waiting: films
                .enumerate()
                .filter(|(_, film)| film.waits)
                .map(|(place, film)| (place, film.jellyfin.item))
                .collect(),
        };
        if of.waiting.is_empty() {
            return forget_play_next(config_dir);
        }
        let mut staged = tempfile::NamedTempFile::new_in(config_dir)?;
        staged.write_all(&serde_json::to_vec(&of)?)?;
        staged.persist(config_dir.join(FILE))?;
        Ok(())
    }

    /// The queue as it was read, with what the last quit wrote about its films. A file that is about
    /// another queue says nothing.
    #[must_use]
    pub fn learn_play_next(mut self, config_dir: &Path) -> Self {
        let path = config_dir.join(FILE);
        let fits = |found: &fs::Metadata| found.is_file() && found.len() <= MAX_BYTES as u64;
        let read = fs::symlink_metadata(&path).ok().filter(fits);
        let Some(of) = read
            .and_then(|_| fs::read(&path).ok())
            .and_then(|bytes| serde_json::from_slice::<Films>(&bytes).ok())
        else {
            return self;
        };
        let mut films: Vec<_> = self
            .entries
            .iter_mut()
            .filter_map(|entry| match entry {
                Entry::Jellyfin(film) => Some(film),
                _ => None,
            })
            .collect();
        let is_there = |(place, item): &(usize, Uuid)| {
            films
                .get(*place)
                .is_some_and(|film| film.jellyfin.item == *item)
        };
        if films.len() == of.films && of.waiting.iter().all(is_there) {
            for (place, _) in of.waiting {
                films[place].waits = true;
            }
        }
        self
    }
}

pub fn forget_play_next(config_dir: &Path) -> io::Result<()> {
    match fs::remove_file(config_dir.join(FILE)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::super::{JellyfinEntry, JellyfinRef};
    use super::*;

    fn queue(films: &[u128]) -> ResumeQueue {
        let film = |id: &u128| {
            Entry::Jellyfin(JellyfinEntry {
                jellyfin: JellyfinRef {
                    profile: "a1".repeat(32),
                    item: Uuid::from_u128(*id),
                    edition: "b2".repeat(32),
                },
                waits: false,
            })
        };
        let file = Entry::Local("/films/current.mkv".into());
        ResumeQueue {
            entries: std::iter::once(file)
                .chain(films.iter().map(film))
                .collect(),
            index: 0,
            position: 5.0,
            playback: None,
        }
    }

    #[test]
    fn the_films_that_wait_are_known_again_and_the_document_says_nothing_of_it() {
        let dir = tempfile::tempdir().unwrap();
        // The same film twice, and only the second one waits.
        let saved = queue(&[1, 2, 1]).with_play_next(&[0, 3]);
        assert_eq!(saved.play_next_rows(), [3], "a file is no film");
        let plain = serde_json::to_string(&queue(&[1, 2, 1]).entries).unwrap();
        assert_eq!(serde_json::to_string(&saved.entries).unwrap(), plain);
        saved.save_play_next(dir.path()).unwrap();

        let read = || queue(&[1, 2, 1]);
        assert_eq!(read().learn_play_next(dir.path()), saved);
        // The file in front of them has gone to the Trash.
        let mut shorter = read();
        shorter.entries.remove(0);
        let shorter = shorter.learn_play_next(dir.path());
        assert_eq!(shorter.play_next_rows(), [2]);

        for other in [&[1, 2][..], &[1, 2, 3], &[1, 2, 1, 1]] {
            let other = queue(other).learn_play_next(dir.path());
            assert!(other.play_next_rows().is_empty(), "{other:?}");
        }
        queue(&[1]).save_play_next(dir.path()).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        for broken in ["", "[]", "{\"films\":3,\"waiting\":[[9,\"x\"]]}"] {
            fs::write(dir.path().join(FILE), broken).unwrap();
            assert_eq!(read().learn_play_next(dir.path()), read());
        }
    }
}
