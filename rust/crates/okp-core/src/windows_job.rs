//! One tool run on Windows: the process, everything it starts, and its temporary files.
//!
//! The single-file `yt-dlp.exe` is a loader that unpacks itself into the temporary folder and
//! runs the real program as a child, which in turn runs ffmpeg. Killing the process this player
//! started would leave the other two at work on the unfinished file. A job object ends them
//! together, also when the player itself goes away.

use std::io;
use std::mem;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};

/// How long a stopped tool may take to let go of its files.
const RELEASE_LIMIT: Duration = Duration::from_secs(5);
const RELEASE_POLL: Duration = Duration::from_millis(20);

/// The job of one tool run. Dropping it ends what is left of the run.
pub struct ToolJob {
    job: OwnedHandle,
    /// Where the tool unpacks itself. A stopped tool leaves its files behind.
    unpacked: Option<TempDir>,
}

impl ToolJob {
    /// A job for the process `command` will start, without a console window. A tool that
    /// works in the `background` gives way to the player; one the viewer waits for does not.
    ///
    /// # Errors
    /// Windows gave no job or no temporary folder.
    pub fn prepare(command: &mut Command, background: bool) -> io::Result<Self> {
        let priority = if background {
            BELOW_NORMAL_PRIORITY_CLASS
        } else {
            0
        };
        let unpacked = tempfile::Builder::new()
            .prefix("ok-player-tool-")
            .tempdir()?;
        command
            .creation_flags(CREATE_NO_WINDOW | priority)
            .env("TEMP", unpacked.path())
            .env("TMP", unpacked.path());
        // SAFETY: both pointers may be null; the handle is checked before it is owned.
        let job = unsafe {
            let handle = CreateJobObjectW(ptr::null(), ptr::null());
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(handle)
        };
        // SAFETY: the structure is plain data, for which zero means "no limit".
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the job is open, and the pointer and the size describe `limits`.
        let set = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                ptr::from_ref(&limits).cast(),
                mem::size_of_val(&limits) as u32,
            )
        };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            job,
            unpacked: Some(unpacked),
        })
    }

    /// Take in the started process. What it starts from now on belongs to the job too.
    ///
    /// # Errors
    /// Windows did not put the process into the job.
    pub fn adopt(&self, child: &Child) -> io::Result<()> {
        // SAFETY: both handles are open.
        if unsafe { AssignProcessToJobObject(self.job.as_raw_handle(), child.as_raw_handle()) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// End every process of the job. They are gone a moment later.
    pub fn stop(&self) {
        // SAFETY: the job is open.
        unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) };
    }

    fn is_running(&self) -> bool {
        // SAFETY: the structure is plain data that the call fills in.
        let mut counts: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { mem::zeroed() };
        // SAFETY: the job is open, and the pointer and the size describe `counts`.
        let known = unsafe {
            QueryInformationJobObject(
                self.job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                ptr::from_mut(&mut counts).cast(),
                mem::size_of_val(&counts) as u32,
                ptr::null_mut(),
            )
        };
        known != 0 && counts.ActiveProcesses > 0
    }
}

impl Drop for ToolJob {
    /// Return once nothing of the run is left, so that the caller can remove its folder.
    fn drop(&mut self) {
        self.stop();
        let deadline = Instant::now() + RELEASE_LIMIT;
        while self.is_running() && Instant::now() < deadline {
            thread::sleep(RELEASE_POLL);
        }
        let Some(unpacked) = self.unpacked.take() else {
            return;
        };
        // Windows may hold the files of an ended process a little longer.
        let folder = unpacked.keep();
        while std::fs::remove_dir_all(&folder).is_err()
            && folder.exists()
            && Instant::now() < deadline
        {
            thread::sleep(RELEASE_POLL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_ends_what_the_tool_started_and_removes_its_files() {
        let mut command = Command::new("cmd.exe");
        // As it is typed: cmd.exe does not know the way Rust escapes quotes.
        command.raw_arg(
            r#"/d /c "echo unpacked> "%TEMP%\file" & cmd.exe /d /c ping -n 60 127.0.0.1 > nul""#,
        );
        let job = ToolJob::prepare(&mut command, true).expect("job");
        let folder = job.unpacked.as_ref().expect("folder").path().to_path_buf();
        let mut child = command.spawn().expect("tool");
        job.adopt(&child).expect("adopted");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !folder.join("file").exists() {
            assert!(Instant::now() < deadline, "the tool did not start");
            thread::sleep(RELEASE_POLL);
        }

        let started = Instant::now();
        drop(job);

        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(!child.wait().expect("exit").success());
        assert!(!folder.exists());
    }
}
