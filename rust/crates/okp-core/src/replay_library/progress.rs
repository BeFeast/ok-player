use super::{Video, VideoId};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::{self, Read};
use std::path::PathBuf;

const CAPACITY: usize = 128;

/// The revision this device watched and the last write whose reply it has not seen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressCursor {
    revision: u64,
    attempted: Option<u64>,
}

impl ProgressCursor {
    pub fn new(revision: u64) -> Self {
        Self {
            revision,
            attempted: None,
        }
    }

    /// Adopt an acknowledged write even when the response was lost. A different newer
    /// position belongs to another viewing session and invalidates local pending progress.
    pub fn reconcile(&mut self, video: &Video) -> bool {
        let Some(revision) = video.progress_revision else {
            return false;
        };
        if revision == self.revision {
            return true;
        }
        if revision > self.revision && self.attempted == Some(video.position_ms) {
            *self = Self::new(revision);
            return true;
        }
        false
    }

    pub fn attempt(&mut self, position_ms: u64) -> u64 {
        self.attempted = Some(position_ms);
        self.revision
    }

    pub fn awaiting_reply(&self) -> bool {
        self.attempted.is_some()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct SavedProgress {
    pub id: VideoId,
    pub cursor: ProgressCursor,
    pub position: u64,
}

#[derive(Deserialize, Serialize)]
struct StoredPositions {
    address: String,
    positions: VecDeque<SavedProgress>,
}

/// A bounded local journal of public progress awaiting acknowledgement.
#[derive(Default)]
pub struct ProgressJournal {
    path: Option<PathBuf>,
    address: String,
    positions: VecDeque<SavedProgress>,
}

impl ProgressJournal {
    pub fn open(path: Option<PathBuf>, address: &str) -> Self {
        let positions = path
            .as_deref()
            .and_then(Self::read)
            .filter(|stored| stored.address == address)
            .map_or_else(VecDeque::new, |stored| stored.positions);
        Self {
            path,
            address: address.to_owned(),
            positions,
        }
    }

    pub fn get(&self, id: &VideoId) -> Option<&SavedProgress> {
        self.positions.iter().find(|saved| &saved.id == id)
    }

    pub fn remember(&mut self, progress: SavedProgress) {
        if self.get(&progress.id) == Some(&progress) {
            return;
        }
        self.positions.retain(|old| old.id != progress.id);
        self.positions.push_back(progress);
        if self.positions.len() > CAPACITY {
            self.positions.pop_front();
        }
        self.save();
    }

    pub fn forget(&mut self, id: &VideoId) {
        if self.get(id).is_some() {
            self.positions.retain(|old| &old.id != id);
            self.save();
        }
    }

    /// History is shared by all configurations, including a previously connected server.
    pub fn forget_from_disk(&mut self, id: &VideoId) {
        self.positions.retain(|old| &old.id != id);
        let Some(mut stored) = self.path.as_deref().and_then(Self::read) else {
            return;
        };
        let count = stored.positions.len();
        stored.positions.retain(|old| &old.id != id);
        if stored.positions.len() != count {
            Self {
                path: self.path.clone(),
                address: stored.address,
                positions: stored.positions,
            }
            .save();
        }
    }

    fn read(path: &std::path::Path) -> Option<StoredPositions> {
        let file = std::fs::File::open(path).ok()?;
        serde_json::from_reader::<_, StoredPositions>(file.take(64 * 1024))
            .ok()
            .filter(|stored| stored.positions.len() <= CAPACITY)
    }

    pub fn clear(&mut self) {
        self.positions.clear();
        self.save();
    }

    fn save(&self) {
        if self.persist().is_err() {
            eprintln!("Could not persist replay positions");
        }
    }

    fn persist(&self) -> io::Result<()> {
        let Some((path, dir)) = self
            .path
            .as_deref()
            .and_then(|path| Some((path, path.parent()?)))
        else {
            return Ok(());
        };
        std::fs::create_dir_all(dir)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(
            temp.as_file_mut(),
            &StoredPositions {
                address: self.address.clone(),
                positions: self.positions.clone(),
            },
        )?;
        temp.persist(path)?;
        Ok(())
    }
}
