//! What was sent to Scribe for a YouTube video, kept until its text is here (#1189).
//!
//! A transcription may cost money, so a job outlives the window, the video and the player that
//! sent it. It belongs to the page of its video: the text is offered there and nowhere else, and
//! sending the same video to the same server again finds the job instead of paying for a second
//! one. What is about to be sent is written down first, so that a lost answer leaves a trace.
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
    /// The sound is on its way, or the answer was lost. Scribe may have it.
    Sending,
    /// Scribe has the sound. The text is not here yet.
    Waiting,
    /// The text is on this computer.
    Ready,
    /// No text will come. The reason says why.
    Failed,
}

/// Why no text will come.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    Failed,
    /// The job or its transcript was removed at Scribe.
    Gone,
    Silent,
    Timing,
}

impl Reason {
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::Failed => "Scribe could not transcribe this video.",
            Self::Gone => "Scribe no longer has the transcript of this video.",
            Self::Silent => "Scribe found no speech in this video.",
            Self::Timing => "The transcript of this video has no usable timing.",
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Job {
    /// The canonical page of the video.
    pub video: String,
    pub server: String,
    /// Zero as long as Scribe has not named it.
    pub job: u64,
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
    /// Seconds since 1970.
    pub sent: u64,
}

impl Job {
    fn is(&self, video: &str, server: &str) -> bool {
        self.video == video && self.server.eq_ignore_ascii_case(server)
    }

    /// Scribe has been silent for too long to be asked by itself.
    #[must_use]
    pub fn is_silent(&self) -> bool {
        self.state == State::Waiting && self.sent < now().saturating_sub(FOLLOWED)
    }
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

    fn change<T>(&self, change: impl FnOnce(&mut Vec<Job>) -> T) -> io::Result<T> {
        let _turn = turn();
        self.change_in_turn(change)
    }

    fn change_in_turn<T>(&self, change: impl FnOnce(&mut Vec<Job>) -> T) -> io::Result<T> {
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
        let result = change(&mut jobs);
        while jobs.len() > MAX_JOBS {
            let done = jobs
                .iter()
                .position(|job| matches!(job.state, State::Ready | State::Failed));
            jobs.remove(done.unwrap_or(0));
        }
        self.write(&self.directory.join(FILE), &serde_json::to_vec(&jobs)?)?;
        Ok(result)
    }

    /// Before the sound of `video` leaves: from now on Scribe may have it. Returns what was known
    /// before, for [`Self::not_sent`].
    pub fn sending(&self, video: &str, server: &str) -> io::Result<Option<Job>> {
        self.put(video, server, 0, State::Sending)
    }

    /// Scribe has accepted the sound of `video`.
    pub fn sent(&self, video: &str, server: &str, job: u64) -> io::Result<()> {
        self.put(video, server, job, State::Waiting).map(drop)
    }

    fn put(&self, video: &str, server: &str, job: u64, state: State) -> io::Result<Option<Job>> {
        self.change(|jobs| {
            let old = jobs.iter().position(|old| old.is(video, server));
            let old = old.map(|at| jobs.remove(at));
            jobs.push(Job {
                video: video.to_owned(),
                server: server.to_owned(),
                job,
                state,
                reason: None,
                sent: now(),
            });
            old
        })
    }

    /// The sound certainly did not arrive. What was known before counts again.
    pub fn not_sent(&self, video: &str, server: &str, before: Option<Job>) -> io::Result<()> {
        self.change(|jobs| {
            let own = |job: &Job| job.is(video, server) && job.state == State::Sending;
            if let Some(at) = jobs.iter().position(own) {
                jobs.remove(at);
                jobs.extend(before);
            }
        })
    }

    /// The job of this video at one server, whatever became of it.
    #[must_use]
    pub fn at(&self, video: &str, server: &str) -> Option<Job> {
        let _turn = turn();
        let mut jobs = self.read().ok()?.into_iter();
        jobs.find(|job| job.is(video, server))
    }

    /// The job of this video to tell about: the last one with a text, or else the last one.
    #[must_use]
    pub fn of(&self, video: &str) -> Option<Job> {
        let _turn = turn();
        let mut jobs = self.read().ok()?;
        jobs.retain(|job| job.video == video);
        let ready = jobs.iter().rposition(|job| job.state == State::Ready);
        ready
            .or(jobs.len().checked_sub(1))
            .map(|at| jobs.remove(at))
    }

    /// The jobs to ask Scribe about, the oldest first.
    #[must_use]
    pub fn waiting(&self) -> Vec<Job> {
        let _turn = turn();
        let mut jobs = self.read().unwrap_or_default();
        jobs.retain(|job| job.state == State::Waiting && !job.is_silent());
        jobs
    }

    /// Keep the finished text, or why there is none. Nothing happens when another job has taken
    /// the place of this one meanwhile, or when it was forgotten.
    pub fn finished(&self, job: &Job, text: Result<&str, Reason>) -> io::Result<()> {
        // One turn for both files, so that a list that is cleared takes the text along.
        let _turn = turn();
        let own = |old: &Job| old.is(&job.video, &job.server) && old.job == job.job;
        if !self.read()?.iter().any(own) {
            return Ok(());
        }
        // The text first: a job is only ready when it is there.
        if let Ok(srt) = text {
            self.write(&self.text_path(job), srt.as_bytes())?;
        }
        self.change_in_turn(|jobs| {
            if let Some(own) = jobs.iter_mut().find(|old| own(old)) {
                (own.state, own.reason) = match text {
                    Ok(_) => (State::Ready, None),
                    Err(reason) => (State::Failed, Some(reason)),
                };
            }
        })
    }

    fn text_path(&self, job: &Job) -> PathBuf {
        let of = format!("{}\n{}", job.video, job.server.to_ascii_lowercase());
        let name = format!("{}.srt", sha256_hex(of.as_bytes()));
        self.directory.join(TEXTS).join(name)
    }

    /// The file with the finished text of this video.
    #[must_use]
    pub fn text(&self, video: &str) -> Option<PathBuf> {
        let job = self.of(video).filter(|job| job.state == State::Ready)?;
        Some(self.text_path(&job)).filter(|path| path.is_file())
    }

    /// The viewer removes what is known of this video.
    pub fn forget(&self, video: &str) -> io::Result<()> {
        let _turn = turn();
        let gone = self.change_in_turn(|jobs| {
            let (gone, kept) = std::mem::take(jobs)
                .into_iter()
                .partition::<Vec<_>, _>(|job| job.video == video);
            *jobs = kept;
            gone
        })?;
        for job in gone {
            absent(std::fs::remove_file(self.text_path(&job)))?;
        }
        Ok(())
    }

    /// The viewer clears the history: the list, the texts and what was kept aside.
    pub fn clear(&self) -> io::Result<()> {
        let _turn = turn();
        absent(std::fs::remove_dir_all(self.directory.join(TEXTS)))?;
        absent(std::fs::remove_file(self.directory.join(FILE)))?;
        let entries = match std::fs::read_dir(&self.directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("scribe-jobs.") && name.ends_with(".bad") {
                absent(std::fs::remove_file(entry.path()))?;
            }
        }
        Ok(())
    }
}

/// What is not there needs no removing.
fn absent(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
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
        jobs.finished(&jobs.of(A).unwrap(), Ok("1\n")).unwrap();
        assert_eq!(
            std::fs::read_to_string(jobs.text(A).unwrap()).unwrap(),
            "1\n"
        );
        assert_eq!(jobs.text(B), None, "not the text of another video");
        jobs.finished(&jobs.of(B).unwrap(), Err(Reason::Silent))
            .unwrap();
        let failed = ScribeJobs::new(folder.path()).of(B).unwrap();
        assert_eq!(
            (failed.state, failed.reason),
            (State::Failed, Some(Reason::Silent))
        );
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
        jobs.finished(&old, Ok("old")).unwrap();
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
                    reason: None,
                    sent: now(),
                })
                .collect();
        })
        .unwrap();
        jobs.sent(B, SERVER, 1000).unwrap();
        assert_eq!(jobs.waiting().len(), MAX_JOBS);
        assert_eq!(jobs.of(&format!("{A}3")), None);
    }

    #[test]
    fn what_is_about_to_be_sent_leaves_a_trace_until_it_is_certain() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        assert_eq!(jobs.sending(A, SERVER).unwrap(), None);
        // The player ends here, or the answer is lost.
        let jobs = ScribeJobs::new(folder.path());
        assert_eq!(jobs.at(A, SERVER).unwrap().state, State::Sending);
        assert!(jobs.waiting().is_empty(), "there is no job to ask about");
        jobs.not_sent(A, SERVER, None).unwrap();
        assert_eq!(jobs.of(A), None);

        // The viewer sends it once more on purpose, and it does not get there.
        jobs.sent(A, SERVER, 7).unwrap();
        let before = jobs.sending(A, SERVER).unwrap();
        jobs.not_sent(A, SERVER, before).unwrap();
        assert_eq!(
            jobs.waiting()[0].job,
            7,
            "the job that was paid for is back"
        );
        // An answer that came is not taken back.
        jobs.not_sent(A, SERVER, None).unwrap();
        assert_eq!(jobs.waiting().len(), 1);
    }

    #[test]
    fn a_second_server_leaves_the_job_and_the_text_of_the_first() {
        const OTHER: &str = "https://other.example.test";
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        jobs.sent(A, SERVER, 5).unwrap();
        jobs.sent(A, OTHER, 5).unwrap();
        assert_eq!(jobs.waiting().len(), 2);
        // The same number at both servers.
        let first = jobs.at(A, "https://SCRIBE.example.test").unwrap();
        jobs.finished(&first, Ok("first")).unwrap();
        assert_eq!(jobs.at(A, OTHER).unwrap().state, State::Waiting);
        let read = || std::fs::read_to_string(jobs.text(A).unwrap()).unwrap();
        assert_eq!(read(), "first");
        let second = jobs.at(A, OTHER).unwrap();
        jobs.finished(&second, Err(Reason::Gone)).unwrap();
        assert_eq!(read(), "first", "a failure hides no text");
        jobs.forget(A).unwrap();
        assert_eq!(jobs.of(A), None);
    }

    #[test]
    fn clearing_removes_the_list_the_texts_and_what_was_kept_aside() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(&folder.path().join("settings"));
        jobs.clear().unwrap();
        std::fs::create_dir(folder.path().join("settings")).unwrap();
        std::fs::write(folder.path().join("settings").join(FILE), "damaged").unwrap();
        std::fs::write(folder.path().join("settings/settings.json"), "{}").unwrap();
        jobs.sent(A, SERVER, 7).unwrap();
        jobs.sent(B, SERVER, 8).unwrap();
        let (a, b) = (jobs.of(A).unwrap(), jobs.of(B).unwrap());
        jobs.finished(&a, Ok("text")).unwrap();
        jobs.clear().unwrap();
        // An answer that was on its way brings nothing back.
        jobs.finished(&b, Ok("late")).unwrap();
        let left: Vec<_> = std::fs::read_dir(folder.path().join("settings"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["settings.json"]);
    }
}
