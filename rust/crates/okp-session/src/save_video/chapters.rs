//! Save a finished video together with the chapters and the facts of its page, or say that it
//! has to be saved as it is. Runs on the copy worker, so it may wait for the disk, the network
//! and ffmpeg.

use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use okp_core::clip_export::{self, ClipExporterConfig};
use okp_core::page_facts::{self, PageFacts};
use okp_core::save_export::{
    SAVE_DOWNLOAD_STAGING_PREFIX, SaveExportCancellation, SaveExportError, SaveExportRequest,
    SaveProgressStage, SaveStagingJournal, SavedVideo, StagedExport,
};
use okp_core::save_remux::{
    MediaOutline, RemuxContainer, RemuxFiles, matroska_args, outline_args, page_ffmetadata,
    remux_args,
};

use super::{RegisteredDownloadStaging, download_folder};

const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// A description of a file takes milliseconds; a sleeping disk needs seconds.
const OUTLINE_LIMIT: Duration = Duration::from_secs(60);
/// One that gets no further for so long hangs. Generous, because it is silent while a slow
/// network folder takes in the end of a large file, and the viewer can cancel at any time.
pub(super) const SILENCE_LIMIT: Duration = Duration::from_secs(15 * 60);
/// Room for the description and the chapters of a page, which ffmpeg prints before the streams.
const MAX_TOOL_TEXT: usize = 1024 * 1024;
/// More than the rest of a disk that is full.
const ROOM_ASKED_FOR: usize = 1024 * 1024;
const PAGE_LIMIT: Duration = Duration::from_secs(12);
const COVER_LIMIT: Duration = Duration::from_secs(15);

/// Where the facts of a page come from when nobody has read it. A test names its own.
#[derive(Clone, Copy)]
pub(super) struct PageSource {
    pub(super) look_up: fn(&str) -> Option<PageFacts>,
    pub(super) cover: fn(&str, &PageFacts) -> Option<Vec<u8>>,
}

impl PageSource {
    pub(super) const NETWORK: Self = Self {
        look_up: page_facts::look_up,
        cover: page_facts::fetch_cover,
    };
}

/// One save as the worker sees it.
pub(super) struct ChapterSave<'a> {
    pub(super) request: &'a SaveExportRequest,
    /// Names the video when its page does not.
    pub(super) title: &'a str,
    /// The player's own ffmpeg, or the one of the system.
    pub(super) ffmpeg: Option<PathBuf>,
    pub(super) pages: PageSource,
    pub(super) cancellation: &'a SaveExportCancellation,
    /// `None` in a private session.
    pub(super) journal: Option<&'a Arc<SaveStagingJournal>>,
    /// [`SILENCE_LIMIT`], or less in a test.
    pub(super) silence_limit: Duration,
}

/// How a run of ffmpeg ended that was not cancelled.
enum CopyEnd {
    Finished,
    /// It refused before it copied anything: the picture may be to blame.
    NotBegun,
    Broken,
}

/// Why there is no Matroska file.
#[derive(Debug)]
pub(super) enum Unmade {
    Cancelled,
    /// The disk of the destination is full, gone or does not let us write.
    Destination(io::Error),
    /// ffmpeg is missing or cannot put these streams into one.
    Container,
}

/// Why the video was not saved with its chapters.
#[derive(Debug)]
pub(super) enum Unsaved {
    /// Nothing is wrong with the save itself: copy the file as it is.
    CopyInstead,
    Cancelled,
    /// A file took the name meanwhile.
    DestinationExists,
}

impl From<SaveExportError> for Unsaved {
    fn from(error: SaveExportError) -> Self {
        match error {
            SaveExportError::Cancelled => Self::Cancelled,
            SaveExportError::DestinationExists => Self::DestinationExists,
            // The plain copy meets the same trouble and names it.
            _ => Self::CopyInstead,
        }
    }
}

impl ChapterSave<'_> {
    /// `report` gets the stage and the bytes written so far.
    pub(super) fn run(
        self,
        mut report: impl FnMut(SaveProgressStage, u64),
    ) -> Result<SavedVideo, Unsaved> {
        let source = self.request.source.as_path();
        let container = source
            .extension()
            .and_then(|extension| extension.to_str())
            .and_then(RemuxContainer::from_extension)
            .ok_or(Unsaved::CopyInstead)?;
        let known = page_facts::recall(&self.request.original_url);
        if known
            .as_ref()
            .is_some_and(|facts| facts.chapters_known && facts.chapters.is_empty())
        {
            return Err(Unsaved::CopyInstead);
        }
        let ffmpeg = self
            .ffmpeg
            .clone()
            .or_else(|| clip_export::discover_ffmpeg(&ClipExporterConfig::default()))
            .ok_or(Unsaved::CopyInstead)?;
        let outline = self.outline(&ffmpeg, container, source)?;
        // A file that brought its own chapters or picture is complete already.
        if outline.chapters > 0 || outline.has_picture() {
            return Err(Unsaved::CopyInstead);
        }
        let duration = outline.duration.ok_or(Unsaved::CopyInstead)?;

        let facts = match known.filter(|facts| facts.chapters_known) {
            Some(facts) => facts,
            None => {
                report(SaveProgressStage::ReadingPage, 0);
                let url = self.request.original_url.clone();
                let look_up = self.pages.look_up;
                self.wait_for(PAGE_LIMIT, move || look_up(&url))?
                    .ok_or(Unsaved::CopyInstead)?
            }
        };
        let document = page_ffmetadata(&facts, self.title, duration).ok_or(Unsaved::CopyInstead)?;
        report(SaveProgressStage::AddingChapters { fraction: None }, 0);
        let cover = if container.takes_cover() {
            let url = self.request.original_url.clone();
            let cover = self.pages.cover;
            self.wait_for(COVER_LIMIT, move || cover(&url, &facts))?
        } else {
            None
        };

        let staged =
            StagedExport::create(self.request.clone(), self.journal.map(|journal| &**journal))?;
        let folder = self.work_folder().ok_or(Unsaved::CopyInstead)?;
        let metadata = folder.staging_path.join("page.txt");
        let picture = folder.staging_path.join("cover.jpg");
        fs::write(&metadata, document).map_err(|_| Unsaved::CopyInstead)?;
        let cover = cover.is_some_and(|jpeg| fs::write(&picture, jpeg).is_ok());

        let mut copy = |cover: bool| {
            let files = RemuxFiles {
                source,
                metadata: &metadata,
                cover: cover.then_some(picture.as_path()),
                output: staged.path(),
            };
            let args = remux_args(container, &outline, &files);
            self.copy_streams(&ffmpeg, &args, duration, |fraction, bytes| {
                let fraction = Some(fraction);
                report(SaveProgressStage::AddingChapters { fraction }, bytes);
            })
        };
        let mut end = copy(cover)?;
        if cover && matches!(end, CopyEnd::NotBegun) {
            // The picture is worth less than the chapters.
            end = copy(false)?;
        }
        if !matches!(end, CopyEnd::Finished) {
            return Err(Unsaved::CopyInstead);
        }
        if !outline.is_kept_by(&self.outline(&ffmpeg, container, staged.path())?) {
            eprintln!("Save video: ffmpeg did not keep the whole video");
            return Err(Unsaved::CopyInstead);
        }
        drop(folder);
        Ok(staged.publish(self.cancellation)?)
    }

    /// Put the streams of the source into a Matroska file, as `yt-dlp` does for a save that
    /// downloads by itself. The file is in a folder of its own beside the destination and
    /// goes with it, also when it stays unfinished.
    pub(super) fn make_matroska(&self) -> Result<(PathBuf, RegisteredDownloadStaging), Unmade> {
        let ffmpeg = self
            .ffmpeg
            .clone()
            .or_else(|| clip_export::discover_ffmpeg(&ClipExporterConfig::default()))
            .ok_or(Unmade::Container)?;
        let folder = self
            .work_folder()
            .ok_or_else(|| Unmade::Destination(io::ErrorKind::NotFound.into()))?;
        let output = folder.staging_path.join("media.mkv");
        let args = matroska_args(&self.request.source, &output);
        let mut heard = String::new();
        let run = self.run_tool(&ffmpeg, &args, self.silence_limit, |line| {
            // A hanging ffmpeg repeats the same time.
            let further = line.starts_with("out_time=") && line != heard;
            if further {
                heard = line.to_owned();
            }
            further
        });
        let (status, text) = match run {
            Ok(ended) => ended,
            Err(Unsaved::Cancelled) => return Err(Unmade::Cancelled),
            Err(_) => return Err(Unmade::Container),
        };
        // The last one is a disk whose files end at 4 GB.
        let full = ["No space left", "quota exceeded", "File too large"]
            .iter()
            .any(|reason| text.contains(reason));
        let written = fs::metadata(&output).is_ok_and(|file| file.len() > 0);
        if status.success() && written && !full {
            return Ok((output, folder));
        }
        eprintln!("Save video: ffmpeg could not make a Matroska file ({status})");
        if full {
            return Err(Unmade::Destination(io::ErrorKind::StorageFull.into()));
        }
        // ffmpeg does not say which of its files failed, so ask the folder itself.
        match fs::write(folder.staging_path.join("room"), vec![0; ROOM_ASKED_FOR]) {
            Ok(()) => Err(Unmade::Container),
            Err(error) => Err(Unmade::Destination(error)),
        }
    }

    /// What ffmpeg says about `file`, which it knows by its content and not only by its name.
    fn outline(
        &self,
        ffmpeg: &Path,
        container: RemuxContainer,
        file: &Path,
    ) -> Result<MediaOutline, Unsaved> {
        let (_, text) = self.run_tool(
            ffmpeg,
            &outline_args(container, file),
            OUTLINE_LIMIT,
            |_| false,
        )?;
        Ok(MediaOutline::parse(&text))
    }

    fn copy_streams(
        &self,
        ffmpeg: &Path,
        args: &[OsString],
        duration: f64,
        mut report: impl FnMut(f64, u64),
    ) -> Result<CopyEnd, Unsaved> {
        let mut bytes = 0;
        let mut done = 0.0;
        let (status, text) = self.run_tool(ffmpeg, args, self.silence_limit, |line| {
            if let Some(size) = line.strip_prefix("total_size=") {
                let written = size.trim().parse().unwrap_or(bytes);
                std::mem::replace(&mut bytes, written) != written
            } else if let Some(fraction) = clip_export::parse_progress_line(line, duration)
                .filter(|sample| !sample.ended)
                .and_then(|sample| sample.fraction)
            {
                // The last report of a file with a cover is the time of that one picture.
                let further = fraction > done;
                if further {
                    done = fraction;
                    report(done, bytes);
                }
                further
            } else {
                false
            }
        })?;
        if status.success() {
            return Ok(CopyEnd::Finished);
        }
        // Its message may name the file, so only the exit is told.
        let reason = if text.contains("No space left") {
            ", no space left"
        } else {
            ""
        };
        eprintln!("Save video: ffmpeg could not add the chapters ({status}{reason})");
        Ok(if done > 0.0 {
            CopyEnd::Broken
        } else {
            CopyEnd::NotBegun
        })
    }

    /// Run ffmpeg to its end and return what it wrote to standard error. A cancellation ends
    /// it at once, and so does `silence_limit` without a line on standard output that `on_line`
    /// calls an advance: a hanging ffmpeg repeats its last report.
    fn run_tool(
        &self,
        ffmpeg: &Path,
        args: &[OsString],
        silence_limit: Duration,
        mut on_line: impl FnMut(&str) -> bool,
    ) -> Result<(ExitStatus, String), Unsaved> {
        if self.cancellation.is_cancelled() {
            return Err(Unsaved::Cancelled);
        }
        let mut tool = Tool::start(ffmpeg, args).map_err(|error| {
            eprintln!("Save video: ffmpeg did not start ({})", error.kind());
            Unsaved::CopyInstead
        })?;
        let (sender, lines) = mpsc::channel();
        let output = tool.child.stdout.take().map(|pipe| {
            thread::spawn(move || {
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            })
        });
        let errors = tool
            .child
            .stderr
            .take()
            .map(|pipe| thread::spawn(move || read_text(pipe)));

        let mut heard = Instant::now();
        let status = loop {
            for line in lines.try_iter() {
                if on_line(&line) {
                    heard = Instant::now();
                }
            }
            if self.cancellation.is_cancelled() {
                return Err(Unsaved::Cancelled);
            }
            match tool.child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if heard.elapsed() < silence_limit => thread::sleep(POLL_INTERVAL),
                _ => {
                    eprintln!("Save video: ffmpeg does not answer");
                    return Err(Unsaved::CopyInstead);
                }
            }
        };
        if let Some(output) = output {
            let _ = output.join();
        }
        for line in lines.try_iter() {
            on_line(&line);
        }
        let text = errors.and_then(|errors| errors.join().ok());
        Ok((status, text.unwrap_or_default()))
    }

    /// Do `work`, which cannot be stopped, on a thread of its own and wait for it no longer than
    /// `limit` or until the save is cancelled.
    fn wait_for<T: Send + 'static>(
        &self,
        limit: Duration,
        work: impl FnOnce() -> Option<T> + Send + 'static,
    ) -> Result<Option<T>, Unsaved> {
        let (sender, result) = mpsc::channel();
        let started = thread::Builder::new()
            .name("okp-save-video-page".to_owned())
            .spawn(move || {
                let _ = sender.send(work());
            });
        if started.is_err() {
            return Ok(None);
        }
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if self.cancellation.is_cancelled() {
                return Err(Unsaved::Cancelled);
            }
            match result.recv_timeout(POLL_INTERVAL) {
                Ok(found) => return Ok(found),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            }
        }
        Ok(None)
    }

    /// A folder for the page and the picture, beside the destination like that of a download, so
    /// that an interrupted save is cleaned up the same way.
    fn work_folder(&self) -> Option<RegisteredDownloadStaging> {
        let parent = self.request.target.parent()?;
        let directory = tempfile::Builder::new()
            .prefix(SAVE_DOWNLOAD_STAGING_PREFIX)
            .tempdir_in(download_folder(parent, std::env::temp_dir()))
            .ok()?;
        let staging_path = directory.path().to_path_buf();
        if let Some(journal) = self.journal {
            let _ = journal.register_download_dir(&staging_path, &self.request.target);
        }
        Some(RegisteredDownloadStaging {
            directory: Some(directory),
            staging_path,
            journal: self.journal.cloned(),
        })
    }
}

/// A running ffmpeg. Dropping it ends the process and waits until it let go of its files.
struct Tool {
    child: Child,
    #[cfg(windows)]
    _job: okp_core::windows_job::ToolJob,
}

impl Tool {
    fn start(program: &Path, args: &[OsString]) -> io::Result<Self> {
        let mut command = Command::new(program);
        command
            .args(args)
            .env_remove("AV_LOG_FORCE_COLOR")
            .env_remove("FFREPORT")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
            // SAFETY: only async-signal-safe calls between fork and exec.
            #[cfg(target_os = "linux")]
            unsafe {
                command.pre_exec(|| {
                    // A player that is killed takes its ffmpeg along.
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        #[cfg(windows)]
        let job = okp_core::windows_job::ToolJob::prepare(&mut command, false)?;
        let child = okp_core::process_spawn::spawn(&mut command)?;
        let tool = Self {
            child,
            #[cfg(windows)]
            _job: job,
        };
        #[cfg(windows)]
        tool._job.adopt(&tool.child)?;
        Ok(tool)
    }
}

impl Drop for Tool {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        #[cfg(unix)]
        if let Ok(group) = libc::pid_t::try_from(self.child.id()) {
            // SAFETY: the child leads a process group of its own and was not waited for yet.
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Read to the end, so that the tool never waits for us, and keep the beginning.
fn read_text(mut pipe: impl Read) -> String {
    let mut text = Vec::new();
    let _ = pipe
        .by_ref()
        .take(MAX_TOOL_TEXT as u64)
        .read_to_end(&mut text);
    let _ = io::copy(&mut pipe, &mut io::sink());
    String::from_utf8_lossy(&text).into_owned()
}

#[cfg(all(test, unix, feature = "engine"))]
mod tests;
