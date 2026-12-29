//! What was sent to Scribe for a YouTube video, kept until its text is here (#1189).
//!
//! A transcription may cost money, so a job outlives the window, the video and the player that
//! sent it. It belongs to the page of its video: the text is offered there and nowhere else, and
//! sending the same video again finds the job instead of paying for a second one.
//!
//! The caller keeps a private session away from here: nothing of it is read or written.
use crate::sha256sums::sha256_hex;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

const FILE: &str = "scribe-jobs.json";
const TEXTS: &str = "scribe-transcripts";
const MAX_FILE: u64 = 1024 * 1024;
const MAX_JOBS: usize = 500;
/// Scribe answers within hours. A job that is silent for longer is not asked about by itself.
const FOLLOWED: u64 = 7 * 24 * 60 * 60;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Scribe has the sound. The text is not here yet.
    Waiting,
    /// The text is on this computer.
    Ready,
    /// Scribe ended it without a text.
    Failed,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Job {
    /// The canonical page of the video.
    pub video: String,
    pub server: String,
    pub job: u64,
    pub state: State,
    /// Seconds since 1970.
    pub sent: u64,
}

/// The jobs in one directory of the player's settings.
#[derive(Clone, Debug)]
pub struct ScribeJobs {
    directory: PathBuf,
}

/// Two windows of one player may finish at once.
fn turn() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

impl ScribeJobs {
    #[must_use]
    pub fn new(directory: &Path) -> Self {
        Self {
            directory: directory.to_owned(),
        }
    }

    fn read(&self) -> io::Result<Vec<Job>> {
        let path = self.directory.join(FILE);
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        if !metadata.is_file() || metadata.len() > MAX_FILE {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // A list that was cut short is as damaged as one that makes no sense.
        serde_json::from_slice(&std::fs::read(path)?).map_err(|_| io::ErrorKind::InvalidData.into())
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let directory = path.parent().unwrap_or(&self.directory);
        std::fs::create_dir_all(directory)?;
        // Only its owner may read a file that `tempfile` made.
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.write_all(bytes)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }

    fn change(&self, change: impl FnOnce(&mut Vec<Job>)) -> io::Result<()> {
        let _turn = turn();
        // A file that cannot be read may still name jobs that were paid for. It is kept aside.
        let mut jobs = match self.read() {
            Ok(jobs) => jobs,
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                let path = self.directory.join(FILE);
                std::fs::rename(&path, path.with_extension(format!("{}.bad", now())))?;
                Vec::new()
            }
            Err(error) => return Err(error),
        };
        change(&mut jobs);
        while jobs.len() > MAX_JOBS {
            let done = jobs.iter().position(|job| job.state != State::Waiting);
            jobs.remove(done.unwrap_or(0));
        }
        self.write(&self.directory.join(FILE), &serde_json::to_vec(&jobs)?)
    }

    /// Scribe has accepted the sound of `video`.
    pub fn sent(&self, video: &str, server: &str, job: u64) -> io::Result<()> {
        self.change(|jobs| {
            jobs.retain(|old| old.video != video);
            jobs.push(Job {
                video: video.to_owned(),
                server: server.to_owned(),
                job,
                state: State::Waiting,
                sent: now(),
            });
        })
    }

    /// The job of this video, whatever became of it.
    #[must_use]
    pub fn of(&self, video: &str) -> Option<Job> {
        let _turn = turn();
        self.read().ok()?.into_iter().find(|job| job.video == video)
    }

    /// The jobs to ask Scribe about, the oldest first.
    #[must_use]
    pub fn waiting(&self) -> Vec<Job> {
        let _turn = turn();
        let since = now().saturating_sub(FOLLOWED);
        let mut jobs = self.read().unwrap_or_default();
        jobs.retain(|job| job.state == State::Waiting && job.sent >= since);
        jobs
    }

    /// Keep the finished text, or None when Scribe ended the job without one. Nothing happens
    /// when another job has taken the place of this one meanwhile.
    pub fn finished(&self, job: &Job, srt: Option<&str>) -> io::Result<()> {
        if self.of(&job.video).is_none_or(|now| now.job != job.job) {
            return Ok(());
        }
        // The text first: a job is only ready when it is there.
        if let Some(srt) = srt {
            self.write(&self.text_path(&job.video), srt.as_bytes())?;
        }
        self.change(|jobs| {
            let mut own = jobs
                .iter_mut()
                .filter(|old| old.video == job.video && old.job == job.job);
            if let Some(own) = own.next() {
                own.state = if srt.is_some() {
                    State::Ready
                } else {
                    State::Failed
                };
            }
        })
    }

    fn text_path(&self, video: &str) -> PathBuf {
        let name = format!("{}.srt", sha256_hex(video.as_bytes()));
        self.directory.join(TEXTS).join(name)
    }

    /// The file with the finished text of this video.
    #[must_use]
    pub fn text(&self, video: &str) -> Option<PathBuf> {
        let ready = self.of(video)?.state == State::Ready;
        Some(self.text_path(video)).filter(|path| ready && path.is_file())
    }

    /// The viewer sends this video again on purpose, or removes what is known of it.
    pub fn forget(&self, video: &str) -> io::Result<()> {
        self.change(|jobs| jobs.retain(|job| job.video != video))?;
        match std::fs::remove_file(self.text_path(video)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "https://www.youtube.com/watch?v=fixture0001";
    const B: &str = "https://www.youtube.com/watch?v=fixture0002";
    const SERVER: &str = "https://scribe.example.test";

    #[test]
    fn a_sent_job_is_known_after_a_restart_and_its_text_belongs_to_its_video() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        assert_eq!((jobs.of(A), jobs.waiting().len()), (None, 0));
        jobs.sent(A, SERVER, 7).unwrap();
        jobs.sent(B, SERVER, 8).unwrap();

        let jobs = ScribeJobs::new(folder.path());
        let numbers: Vec<_> = jobs.waiting().iter().map(|job| job.job).collect();
        assert_eq!(numbers, [7, 8]);
        assert_eq!(jobs.text(A), None);
        jobs.finished(&jobs.of(A).unwrap(), Some("1\n")).unwrap();
        assert_eq!(
            std::fs::read_to_string(jobs.text(A).unwrap()).unwrap(),
            "1\n"
        );
        assert_eq!(jobs.text(B), None, "not the text of another video");
        jobs.finished(&jobs.of(B).unwrap(), None).unwrap();
        assert_eq!(jobs.of(B).unwrap().state, State::Failed);
        assert!(jobs.waiting().is_empty());

        jobs.forget(A).unwrap();
        assert_eq!((jobs.of(A), jobs.text(A)), (None, None));
        let texts = std::fs::read_dir(folder.path().join(TEXTS)).unwrap();
        assert_eq!(texts.count(), 0);
    }

    #[test]
    fn a_late_answer_of_an_older_job_changes_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        jobs.sent(A, SERVER, 7).unwrap();
        let old = jobs.of(A).unwrap();
        jobs.sent(A, SERVER, 9).unwrap();
        jobs.finished(&old, Some("old")).unwrap();
        let now = jobs.of(A).unwrap();
        assert_eq!((now.job, now.state), (9, State::Waiting));
        assert_eq!(jobs.text(A), None);
    }

    #[test]
    fn a_damaged_list_is_kept_aside_and_a_silent_job_is_not_asked_about_forever() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        std::fs::write(folder.path().join(FILE), "[{\"job\":12").unwrap();
        assert!(jobs.waiting().is_empty());
        jobs.sent(A, SERVER, 7).unwrap();
        let kept = std::fs::read_dir(folder.path())
            .unwrap()
            .filter_map(Result::ok)
            .find(|entry| entry.path().extension().is_some_and(|ext| ext == "bad"))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(kept.path()).unwrap(),
            "[{\"job\":12"
        );
        jobs.change(|jobs| jobs[0].sent = now() - FOLLOWED - 1)
            .unwrap();
        assert!(jobs.waiting().is_empty());
        assert_eq!(jobs.of(A).unwrap().job, 7, "the viewer can still ask");
    }

    #[test]
    fn a_full_list_gives_up_what_is_done_before_what_is_paid_and_not_here() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        jobs.change(|list| {
            *list = (0..MAX_JOBS as u64)
                .map(|n| Job {
                    video: format!("{A}{n}"),
                    server: SERVER.to_owned(),
                    job: n + 1,
                    state: if n == 3 { State::Ready } else { State::Waiting },
                    sent: now(),
                })
                .collect();
        })
        .unwrap();
        jobs.sent(B, SERVER, 1000).unwrap();
        assert_eq!(jobs.waiting().len(), MAX_JOBS);
        assert_eq!(jobs.of(&format!("{A}3")), None);
    }
}
