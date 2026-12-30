use super::{Video, VideoId, resume_position};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::{self, Read};
use std::path::PathBuf;

const CAPACITY: usize = 128;

// mpv and AVPlayer can start on a neighboring frame or report the first sample
// a little late. This tolerance applies to choosing a write baseline, never to
// acknowledging a PUT, whose exact integer position is part of the contract.
const START_TOLERANCE_MS: u64 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayWrite {
    None,
    Immediate(ProgressCursor),
    Deferred {
        revision: u64,
        server_position_ms: u64,
    },
}

impl ReplayWrite {
    pub fn cursor_after_viewing(
        self,
        last_played_ms: Option<u64>,
        preview: &crate::watch_activity::PreviewGuard,
    ) -> Option<ProgressCursor> {
        let last_played_ms = last_played_ms?;
        match self {
            Self::Immediate(cursor) => Some(cursor),
            Self::Deferred {
                revision,
                server_position_ms,
            } if last_played_ms > server_position_ms || !preview.keeps_the_end() => {
                Some(ProgressCursor::new(revision))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayStart {
    pub position_ms: Option<u64>,
    pub write: ReplayWrite,
}

impl ReplayStart {
    pub fn seconds(self) -> Option<f64> {
        self.position_ms.map(|position| position as f64 / 1000.0)
    }
}

pub fn select_replay_start(
    video: Option<&Video>,
    pending: Option<&SavedProgress>,
    history_ms: Option<u64>,
    explicit_ms: Option<u64>,
    automatic_resume: bool,
) -> ReplayStart {
    let local = explicit_ms.or(if automatic_resume { history_ms } else { None });
    let Some((video, revision)) = video.and_then(|video| Some((video, video.progress_revision?)))
    else {
        return ReplayStart {
            position_ms: local,
            write: ReplayWrite::None,
        };
    };
    let pending = pending.and_then(|saved| {
        let mut cursor = saved.cursor;
        (saved.id == video.id && cursor.reconcile(video)).then_some((saved.position, cursor))
    });
    let blank = revision == 0 && video.position_ms == 0;
    let (preferred, cursor) = pending.unwrap_or((video.position_ms, ProgressCursor::new(revision)));
    let preferred = resume_position(preferred, video.metadata.duration_ms);
    let position = explicit_ms.unwrap_or_else(|| {
        if !automatic_resume {
            0
        } else if blank && pending.is_none() {
            history_ms.unwrap_or(0)
        } else {
            preferred
        }
    });
    let server_start = resume_position(video.position_ms, video.metadata.duration_ms);
    let write = if blank
        || position.abs_diff(preferred) <= START_TOLERANCE_MS
        || position.abs_diff(server_start) <= START_TOLERANCE_MS
    {
        ReplayWrite::Immediate(cursor)
    } else {
        ReplayWrite::Deferred {
            revision,
            server_position_ms: video.position_ms,
        }
    };
    ReplayStart {
        position_ms: Some(position),
        write,
    }
}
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
            .as_ref()
            .and_then(|path| std::fs::File::open(path).ok())
            .and_then(|file| {
                serde_json::from_reader::<_, StoredPositions>(file.take(64 * 1024)).ok()
            })
            .filter(|stored| stored.address == address && stored.positions.len() <= CAPACITY)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay_library::{Metadata, State};
    use std::time::{Duration, Instant};

    fn video(position_ms: u64, progress_revision: Option<u64>) -> Video {
        Video {
            id: VideoId::from_url("https://youtu.be/abcdefghijk").unwrap(),
            state: State::Ready,
            metadata: Metadata::default(),
            position_ms,
            progress_revision,
            file_url: None,
            error: None,
        }
    }

    #[test]
    fn starts_from_one_baseline_and_does_not_adopt_an_unrelated_revision() {
        use ReplayWrite::{Deferred, Immediate, None as NoWrite};
        let latest = video(900_000, Some(7));
        let old = video(76_033, Some(0));
        let blank = video(0, Some(0));
        let legacy = video(80_000, None);
        let history = Some(420_000);
        let cursor = ProgressCursor::new(7);
        let delayed = Deferred {
            revision: 7,
            server_position_ms: 900_000,
        };
        let table = [
            (
                "Up Next after Apple TV",
                Some(&latest),
                None,
                true,
                900_000,
                Immediate(cursor),
            ),
            (
                "explicit beginning",
                Some(&latest),
                Some(0),
                true,
                0,
                delayed,
            ),
            ("resume disabled", Some(&latest), None, false, 0, delayed),
            (
                "late list matches a neighboring frame",
                Some(&latest),
                Some(900_400),
                true,
                900_400,
                Immediate(cursor),
            ),
            (
                "late list disagrees with the actual start",
                Some(&latest),
                Some(31_000),
                true,
                31_000,
                delayed,
            ),
            (
                "old record with revision zero and a real place",
                Some(&old),
                None,
                true,
                76_033,
                Immediate(ProgressCursor::new(0)),
            ),
            (
                "untouched record uses History",
                Some(&blank),
                None,
                true,
                420_000,
                Immediate(ProgressCursor::new(0)),
            ),
            (
                "legacy service uses History",
                Some(&legacy),
                None,
                true,
                420_000,
                NoWrite,
            ),
            (
                "missing server record uses History",
                None,
                None,
                true,
                420_000,
                NoWrite,
            ),
        ];
        for (name, video, explicit, automatic, position, write) in table {
            assert_eq!(
                select_replay_start(video, None, history, explicit, automatic),
                ReplayStart {
                    position_ms: Some(position),
                    write,
                },
                "{name}"
            );
        }
    }

    #[test]
    fn a_short_preview_and_an_unplayed_open_cannot_move_shared_progress() {
        let video = video(900_000, Some(7));
        let start = select_replay_start(Some(&video), None, None, Some(0), true);
        let mut preview = crate::watch_activity::PreviewGuard::after_the_end();
        let now = Instant::now();
        assert_eq!(start.write.cursor_after_viewing(None, &preview), None);
        for elapsed in 0..=60 {
            preview.observe(now + Duration::from_secs(elapsed), elapsed as f64, true);
        }
        assert_eq!(
            start.write.cursor_after_viewing(Some(60_000), &preview),
            None
        );
        assert_eq!(
            start.write.cursor_after_viewing(Some(901_000), &preview),
            Some(ProgressCursor::new(7))
        );
        for elapsed in 61..=300 {
            preview.observe(now + Duration::from_secs(elapsed), elapsed as f64, true);
        }
        assert_eq!(
            start.write.cursor_after_viewing(Some(300_000), &preview),
            Some(ProgressCursor::new(7))
        );
    }
}
