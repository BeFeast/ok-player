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
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

const FILE: &str = "scribe-jobs.json";
const TEXTS: &str = "scribe-transcripts";
const MAX_FILE: u64 = 1024 * 1024;
const MAX_JOBS: usize = 500;
/// Scribe answers within hours. A job that is silent for longer is not asked about by itself.
const FOLLOWED: u64 = 7 * 24 * 60 * 60;
/// A proxy may say that nothing is there while Scribe starts again. Only a second such answer
/// after this many seconds ends a job.
const GONE_AFTER: u64 = 60;
/// A first such answer from an earlier day says nothing about today.
const FORGOTTEN_AFTER: u64 = 24 * 60 * 60;
/// Between two questions about a job that is in doubt.
const SELDOM: u64 = 60 * 60;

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
    /// `video`: "this video" beside the video itself, or its title.
    #[must_use]
    pub fn message(self, video: &str) -> String {
        match self {
            Self::Failed => format!("Scribe could not transcribe {video}."),
            Self::Gone => format!("Scribe no longer has the transcript of {video}."),
            Self::Silent => format!("Scribe found no speech in {video}."),
            Self::Timing => format!("The transcript of {video} has no usable timing."),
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
    /// When Scribe last said that a job of more than a week is still not done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unfinished: Option<u64>,
    /// When a server first said that there is no such job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    missing: Option<u64>,
    /// When the server last did not find the job with a token. It may be the token of somebody
    /// else, so this ends nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unfound: Option<u64>,
    /// The server took it from this network without a token. Only that way in can say that the
    /// job is gone.
    #[serde(default)]
    pub trusted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Where the server lets this network in without a token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<Ipv4Addr>,
}

/// What is about to be sent, and where.
#[derive(Clone, Copy, Debug)]
pub struct Upload<'a> {
    /// The canonical page of the video.
    pub video: &'a str,
    pub server: &'a str,
    pub title: Option<&'a str>,
    pub ip: Option<Ipv4Addr>,
}

/// When this player began to ask. The first [`ScribeJobs`] sets it: were it the first question, an
/// answer from the second before would count as one of an earlier start.
fn started() -> u64 {
    static STARTED: OnceLock<u64> = OnceLock::new();
    *STARTED.get_or_init(now)
}

impl Job {
    fn is(&self, video: &str, server: &str) -> bool {
        self.video == video && self.server.eq_ignore_ascii_case(server)
    }

    /// Scribe itself has said, more than a week after it got the sound, that it is not done. A
    /// player that was closed for that week has yet to ask. It goes on asking, only less often.
    #[must_use]
    pub fn is_silent(&self) -> bool {
        self.state == State::Waiting && self.unfinished.is_some()
    }

    /// The server did not find it with the token that was entered.
    #[must_use]
    pub fn is_unfound(&self) -> bool {
        self.state == State::Waiting && self.unfound.is_some()
    }

    /// Whether to ask now. One in doubt is asked about at the start of the player and then seldom.
    fn is_due(&self) -> bool {
        self.unfinished
            .max(self.unfound)
            .is_none_or(|last| last < started() || now().saturating_sub(last) >= SELDOM)
    }

    /// The video by its title, for a message beside another one.
    #[must_use]
    pub fn name(&self) -> String {
        self.title
            .as_ref()
            .map_or("a video you sent".to_owned(), |title| format!("“{title}”"))
    }
}

/// The jobs in one directory of the player's settings.
#[derive(Clone, Debug)]
pub struct ScribeJobs {
    directory: PathBuf,
}

/// Whether `name` is that of a file with a finished text, as [`ScribeJobs`] calls it.
pub(crate) fn is_text_file(name: &str) -> bool {
    name.strip_suffix(".srt").is_some_and(|code| {
        code.len() == 64
            && code
                .bytes()
                .all(|it| matches!(it, b'0'..=b'9' | b'a'..=b'f'))
    })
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
        started();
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

    /// Before the sound leaves: from now on Scribe may have it. Returns what was known before, for
    /// [`Self::not_sent`]. Nothing may leave when this fails.
    pub fn sending(&self, upload: Upload<'_>) -> io::Result<Option<Job>> {
        self.change(|jobs| {
            let old = jobs
                .iter()
                .position(|old| old.is(upload.video, upload.server));
            let old = old.map(|at| jobs.remove(at));
            jobs.push(Job {
                video: upload.video.to_owned(),
                server: upload.server.to_owned(),
                job: 0,
                state: State::Sending,
                reason: None,
                sent: now(),
                unfinished: None,
                missing: None,
                unfound: None,
                trusted: upload.ip.is_some(),
                transcript: None,
                title: upload.title.map(str::to_owned),
                ip: upload.ip,
            });
            old
        })
    }

    /// Scribe has accepted the sound. False when the viewer has cleared the list or forgotten the
    /// video since it left: then it does not come back.
    pub fn accepted(&self, video: &str, server: &str, job: u64) -> io::Result<bool> {
        let _turn = turn();
        let texts = self.change_in_turn(|jobs| {
            let own = |old: &&mut Job| old.is(video, server) && old.state == State::Sending;
            let own = jobs.iter_mut().find(own)?;
            (own.job, own.state, own.sent) = (job, State::Waiting, now());
            Some(
                jobs.iter()
                    .map(|job| self.text_path(job))
                    .collect::<Vec<_>>(),
            )
        })?;
        let Some(texts) = texts else {
            return Ok(false);
        };
        // The text of the job that this one replaces goes with it.
        for old in std::fs::read_dir(self.directory.join(TEXTS))
            .into_iter()
            .flatten()
            .flatten()
        {
            if !texts.contains(&old.path()) {
                let _ = std::fs::remove_file(old.path());
            }
        }
        Ok(true)
    }

    /// The server lets this network in at `ip`, so it can be asked without a token.
    pub fn reachable_at(&self, job: &Job, ip: Ipv4Addr) -> io::Result<()> {
        self.update(job, |own| own.ip = Some(ip))
    }

    /// Another token was entered: what the last one did not find may be there.
    pub fn look_again(&self, job: &Job) -> io::Result<()> {
        self.update(job, |own| (own.missing, own.unfound) = (None, None))
    }

    /// Both at once, for a job that somebody else has sent.
    pub fn sent(&self, video: &str, server: &str, job: u64) -> io::Result<()> {
        self.sending(Upload {
            video,
            server,
            title: None,
            ip: None,
        })?;
        self.accepted(video, server, job).map(drop)
    }

    /// Change the entry of this job, unless another one has taken its place.
    fn update(&self, job: &Job, update: impl FnOnce(&mut Job)) -> io::Result<()> {
        self.change(|jobs| {
            let own = |old: &&mut Job| old.is(&job.video, &job.server) && old.job == job.job;
            if let Some(own) = jobs.iter_mut().find(own) {
                update(own);
            }
        })
    }

    /// Scribe has said that the job is not done yet.
    pub fn unfinished(&self, job: &Job) -> io::Result<()> {
        let old = job.sent < now().saturating_sub(FOLLOWED);
        // The usual answer changes nothing, and is not worth a write every few seconds.
        if !old && job.missing.is_none() && job.unfound.is_none() {
            return Ok(());
        }
        self.update(job, |own| {
            (own.missing, own.unfound) = (None, None);
            own.unfinished = old.then(now);
        })
    }

    /// The server has said that there is no such job, to the same kind of access that sent it.
    /// True when that is certain. With a token it never is: after a restart nobody knows whether
    /// it is the token of the same account.
    pub fn missing(&self, job: &Job) -> io::Result<bool> {
        let passed = |first| now().saturating_sub(first);
        match job.missing.map(passed) {
            Some(passed) if passed < GONE_AFTER => Ok(false),
            Some(passed) if passed <= FORGOTTEN_AFTER => {
                if job.trusted {
                    return Ok(true);
                }
                self.update(job, |own| own.unfound = Some(now()))?;
                Ok(false)
            }
            _ => {
                self.update(job, |own| own.missing = Some(now()))?;
                Ok(false)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn edit(&self, edit: impl FnMut(&mut Job)) {
        self.change(|jobs| jobs.iter_mut().for_each(edit)).unwrap();
    }

    /// As if `seconds` had passed since then.
    #[cfg(test)]
    pub(crate) fn age(&self, seconds: u64) {
        self.edit(|job| {
            job.sent -= seconds;
            for time in [&mut job.missing, &mut job.unfinished, &mut job.unfound] {
                *time = time.map(|at| at - seconds);
            }
        });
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

    /// The job of this video at one server, whatever became of it. An error when the list is there
    /// and cannot be read: then nobody knows. A damaged one is kept aside with the next change.
    pub fn find(&self, video: &str, server: &str) -> io::Result<Option<Job>> {
        let _turn = turn();
        match self.read() {
            Err(error) if error.kind() == io::ErrorKind::InvalidData => Ok(None),
            jobs => Ok(jobs?.into_iter().find(|job| job.is(video, server))),
        }
    }

    #[must_use]
    pub fn at(&self, video: &str, server: &str) -> Option<Job> {
        self.find(video, server).ok().flatten()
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

    /// The jobs whose text may still come, the oldest first.
    #[must_use]
    pub fn waiting(&self) -> Vec<Job> {
        let _turn = turn();
        let mut jobs = self.read().unwrap_or_default();
        jobs.retain(|job| job.state == State::Waiting);
        jobs
    }

    /// Those to ask Scribe about now.
    #[must_use]
    pub fn due(&self) -> Vec<Job> {
        let mut jobs = self.waiting();
        jobs.retain(Job::is_due);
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
                own.transcript = job.transcript;
                (own.state, own.reason) = match text {
                    Ok(_) => (State::Ready, None),
                    Err(reason) => (State::Failed, Some(reason)),
                };
            }
        })
    }

    fn text_path(&self, job: &Job) -> PathBuf {
        // With its number: the text of a new job is another one.
        let of = format!(
            "{}\n{}\n{}",
            job.video,
            job.server.to_ascii_lowercase(),
            job.job
        );
        let name = format!("{}.srt", sha256_hex(of.as_bytes()));
        self.directory.join(TEXTS).join(name)
    }

    /// The file with the finished text of this video.
    #[must_use]
    pub fn text(&self, video: &str) -> Option<PathBuf> {
        self.text_of(&self.of(video)?)
    }

    #[must_use]
    pub fn text_of(&self, job: &Job) -> Option<PathBuf> {
        let path = (job.state == State::Ready).then(|| self.text_path(job))?;
        path.is_file().then_some(path)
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

    fn to(server: &str) -> Upload<'_> {
        Upload {
            video: A,
            server,
            title: Some("A Talk"),
            ip: None,
        }
    }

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
    fn the_file_of_a_text_is_known_by_its_name() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        jobs.sent(A, SERVER, 7).unwrap();
        jobs.finished(&jobs.of(A).unwrap(), Ok("text")).unwrap();
        let file = jobs.text(A).unwrap();
        assert!(is_text_file(file.file_name().unwrap().to_str().unwrap()));
        assert!(!is_text_file("film.srt"));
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
        jobs.age(FOLLOWED + 1);
        assert_eq!(jobs.waiting().len(), 1, "nobody has asked in that week");
        jobs.unfinished(&jobs.of(A).unwrap()).unwrap();
        assert!(jobs.of(A).unwrap().is_silent());
        assert_eq!((jobs.due().len(), jobs.waiting().len()), (0, 1));
        jobs.age(SELDOM);
        assert_eq!(
            jobs.due().len(),
            1,
            "it is asked about again, only less often"
        );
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
                    unfinished: None,
                    missing: None,
                    unfound: None,
                    trusted: false,
                    transcript: None,
                    title: None,
                    ip: None,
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
        assert_eq!(jobs.sending(to(SERVER)).unwrap(), None);
        // The player ends here, or the answer is lost.
        let jobs = ScribeJobs::new(folder.path());
        assert_eq!(jobs.at(A, SERVER).unwrap().state, State::Sending);
        assert!(jobs.waiting().is_empty(), "there is no job to ask about");
        jobs.not_sent(A, SERVER, None).unwrap();
        assert_eq!(jobs.of(A), None);

        // The viewer sends it once more on purpose, and it does not get there.
        jobs.sent(A, SERVER, 7).unwrap();
        let before = jobs.sending(to(SERVER)).unwrap();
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

    #[test]
    fn an_upload_that_ends_after_a_cleared_history_brings_nothing_back() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        jobs.sending(to(SERVER)).unwrap();
        jobs.clear().unwrap();
        assert!(!jobs.accepted(A, SERVER, 7).unwrap());
        assert_eq!(jobs.of(A), None);
        jobs.sending(to(SERVER)).unwrap();
        assert!(jobs.accepted(A, SERVER, 7).unwrap());
        assert_eq!(jobs.of(A).unwrap().name(), "“A Talk”");
    }

    #[test]
    fn only_a_second_answer_after_a_while_says_that_a_job_is_gone() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        let home = Some(Ipv4Addr::new(192, 0, 2, 8));
        jobs.sending(Upload {
            ip: home,
            ..to(SERVER)
        })
        .unwrap();
        jobs.accepted(A, SERVER, 7).unwrap();
        let ask = || jobs.missing(&jobs.of(A).unwrap()).unwrap();
        assert_eq!([ask(), ask()], [false, false], "the same moment");
        jobs.age(FORGOTTEN_AFTER + 1);
        assert!(!ask(), "the first one was on another day");
        jobs.age(GONE_AFTER);
        // It is there again: the count begins anew.
        jobs.unfinished(&jobs.of(A).unwrap()).unwrap();
        assert!(!ask());
        jobs.age(GONE_AFTER);
        assert!(ask());
    }

    #[test]
    fn a_list_that_cannot_be_read_is_not_an_empty_one() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        assert!(jobs.find(A, SERVER).unwrap().is_none());
        // A folder stands where the settings should be a folder of files.
        let file = folder.path().join("file");
        std::fs::write(&file, "").unwrap();
        let jobs = ScribeJobs::new(&file);
        assert!(jobs.find(A, SERVER).is_err());
        assert!(jobs.sending(to(SERVER)).is_err());
    }

    #[test]
    fn a_token_that_finds_no_job_ends_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        jobs.sent(A, SERVER, 7).unwrap();
        let ask = || jobs.missing(&jobs.of(A).unwrap()).unwrap();
        assert!(!ask());
        jobs.age(GONE_AFTER);
        assert!(!ask(), "it may be the token of somebody else");
        let job = jobs.of(A).unwrap();
        assert!(job.is_unfound() && jobs.due().is_empty());
        jobs.look_again(&job).unwrap();
        assert!(!jobs.of(A).unwrap().is_unfound());
        assert_eq!(jobs.due().len(), 1);
    }

    #[test]
    fn a_new_job_has_a_text_of_its_own_and_the_old_one_goes() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        let finish = |text| {
            jobs.finished(&jobs.of(A).unwrap(), Ok(text)).unwrap();
            jobs.text(A).unwrap()
        };
        jobs.sent(A, SERVER, 7).unwrap();
        let old = finish("old");
        // Sent again, and not arrived: the old one still counts.
        let before = jobs.sending(to(SERVER)).unwrap();
        jobs.not_sent(A, SERVER, before).unwrap();
        assert_eq!(jobs.text(A).as_ref(), Some(&old));
        jobs.sent(A, SERVER, 8).unwrap();
        assert!(!old.exists());
        assert_ne!(finish("new"), old);
    }
}
