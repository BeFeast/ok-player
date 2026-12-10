use super::*;

use std::io;
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use okp_core::media_download::{
    DownloadContainer, DownloadJobId, DownloadPurpose, MediaDownloadEvent, MediaDownloadOutcome,
    MediaDownloadRequest,
};
use okp_core::replay_cache::ReplayCachePin;
use okp_core::save_export::{
    SaveExportCancellation, SaveExportError, SaveExportProgress, SaveExportRequest, SaveMediaPlan,
    SavePickerDecision, SavePickerOutcome, SaveVideoSnapshot, SavedVideo, SavedVideoIndex,
    decide_after_picker, export_saved_video, should_persist_saved_mapping,
};
use okp_session::media_download::MediaDownloadJob;

const SAVE_JOB_POLL_INTERVAL: Duration = Duration::from_millis(50);
// An explicit destination, rather than the replay cache, owns capacity. Keep a
// finite adapter bound without applying the automatic cache's 5 GiB budget.
const EXPLICIT_SAVE_MAX_BYTES: u64 = u64::MAX;

#[derive(Default)]
pub(crate) struct SaveVideoSession {
    picker_open: bool,
    closing: bool,
    active: Option<Rc<RefCell<SaveVideoJob>>>,
    store: SavedVideoStore,
}

impl SaveVideoSession {
    fn busy(&self) -> bool {
        self.closing || self.picker_open || self.active.is_some()
    }
}

enum SaveSourceGuard {
    ReplayCache { _pin: ReplayCachePin },
    DownloadStaging { _directory: tempfile::TempDir },
}

struct PreparedSave {
    snapshot: Box<SaveVideoSnapshot>,
    source_guard: Option<Arc<SaveSourceGuard>>,
}

pub(crate) fn start_save_video(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    original_url: String,
    requested_title: Option<String>,
) {
    if state.borrow().save_video.busy() {
        save_video_notice(&status_toast, "A video save is already open");
        return;
    }

    let prepared = {
        let mut player = state.borrow_mut();
        let format_selector = configured_url_load_options(&player.settings, &original_url)
            .ytdl_format()
            .map(str::to_owned);
        let private_at_start = player.private_session;
        let current_title = (current_history_source(&player)
            == Some(PlaylistItem::Url(original_url.clone())))
        .then(|| current_media_title(&player));
        let history_title = player
            .history
            .search("")
            .into_iter()
            .find(|item| item.path == original_url)
            .map(|item| item.title);
        let title = save_video_title(requested_title, current_title, history_title);

        let acquired = if private_at_start {
            None
        } else {
            player
                .replay_cache
                .acquire(&original_url, format_selector.as_deref())
        };
        match acquired {
            Some(acquired) => PreparedSave {
                snapshot: Box::new(SaveVideoSnapshot {
                    original_url,
                    title,
                    format_selector,
                    private_at_start,
                    media: SaveMediaPlan::ReadyCache {
                        source: acquired.path,
                        extension: acquired.extension,
                    },
                }),
                source_guard: Some(Arc::new(SaveSourceGuard::ReplayCache {
                    _pin: acquired.pin,
                })),
            },
            None => PreparedSave {
                snapshot: Box::new(SaveVideoSnapshot {
                    original_url,
                    title,
                    format_selector,
                    private_at_start,
                    media: SaveMediaPlan::DownloadMatroska,
                }),
                source_guard: None,
            },
        }
    };

    open_prepared_save_picker(parent, state, status_toast, prepared);
}

/// Show a Save video toast; under `OKP_DEBUG_INTERACTIONS` also print it for smokes.
fn save_video_notice(status_toast: &StatusToast, message: &str) {
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
        eprintln!("interaction: save-video-notice={message}");
    }
    status_toast.show(message);
}

/// Test-only: start Save video for the online video given at launch once it plays, as
/// the More menu row would.
pub(crate) fn start_save_video_after_load_for_tests(
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) {
    if env::var_os("OKP_OPEN_SAVE_VIDEO_AFTER_LOAD").is_none() {
        return;
    }
    let parent = parent.clone();
    let state = Rc::clone(state);
    let status_toast = Rc::clone(status_toast);
    glib::timeout_add_local(Duration::from_millis(200), move || {
        let url = {
            let player = state.borrow();
            (player.media_load_state == network_media::MediaLoadState::Playing)
                .then(|| player.current_url.clone())
                .flatten()
        };
        match url {
            Some(url) => {
                start_save_video(
                    &parent,
                    Rc::clone(&state),
                    Rc::clone(&status_toast),
                    url,
                    None,
                );
                glib::ControlFlow::Break
            }
            None => glib::ControlFlow::Continue,
        }
    });
}

fn save_video_title(
    requested: Option<String>,
    current: Option<String>,
    history: Option<String>,
) -> String {
    [requested, current, history]
        .into_iter()
        .flatten()
        .find(|title| !title.trim().is_empty())
        .unwrap_or_else(|| "Online video".to_owned())
}

fn open_prepared_save_picker(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    prepared: PreparedSave,
) {
    {
        let mut player = state.borrow_mut();
        if player.save_video.busy() {
            save_video_notice(&status_toast, "A video save is already open");
            return;
        }
        player.save_video.picker_open = true;
    }

    let parent_for_result = parent.clone();
    open_save_destination_dialog(parent, (*prepared.snapshot).clone(), move |decision| {
        {
            let mut player = state.borrow_mut();
            player.save_video.picker_open = false;
            if player.save_video.closing {
                return;
            }
        }
        match decision {
            SavePickerDecision::NoWork => {}
            SavePickerDecision::PickerFailed(error) => {
                eprintln!("Save video destination chooser failed: {error}");
                save_video_notice(&status_toast, "Could not open the Save video chooser");
            }
            SavePickerDecision::ExtensionMismatch {
                required_extension, ..
            } => {
                save_video_notice(
                    &status_toast,
                    &format!("Choose a .{required_extension} name for this video"),
                );
                open_prepared_save_picker(&parent_for_result, state, status_toast, prepared);
            }
            SavePickerDecision::ExportReady {
                request,
                private_at_start: _,
            } => match SaveVideoJob::copy(&parent_for_result, prepared, request) {
                Ok(job) => activate_save_job(&parent_for_result, state, status_toast, job),
                Err((message, prepared)) => {
                    save_video_notice(&status_toast, &message);
                    open_prepared_save_picker(&parent_for_result, state, status_toast, prepared);
                }
            },
            SavePickerDecision::DownloadReady {
                target,
                original_url: _,
                format_selector: _,
                private_at_start: _,
            } => match SaveVideoJob::download(&parent_for_result, prepared, target) {
                Ok(job) => activate_save_job(&parent_for_result, state, status_toast, job),
                Err(BeginSaveError {
                    message,
                    prepared,
                    choose_again,
                }) => {
                    eprintln!("Could not begin Save video: {message}");
                    save_video_notice(&status_toast, &message);
                    if choose_again {
                        open_prepared_save_picker(
                            &parent_for_result,
                            state,
                            status_toast,
                            prepared,
                        );
                    }
                }
            },
        }
    });
}

struct BeginSaveError {
    message: String,
    prepared: PreparedSave,
    choose_again: bool,
}

enum SaveJobWork {
    Downloading {
        download: MediaDownloadJob,
    },
    Copying {
        cancellation: SaveExportCancellation,
        receiver: mpsc::Receiver<CopyEvent>,
        worker: Option<JoinHandle<()>>,
    },
    Idle,
}

enum CopyEvent {
    Progress(SaveExportProgress),
    Terminal(Result<SavedVideo, SaveExportError>),
}

struct SaveVideoJob {
    snapshot: Box<SaveVideoSnapshot>,
    source_guard: Option<Arc<SaveSourceGuard>>,
    target: PathBuf,
    work: SaveJobWork,
    progress: SaveProgressDialog,
    finalizing: bool,
    cancel_requested: bool,
}

enum SaveJobPoll {
    Pending,
    Saved {
        video: SavedVideo,
        private_at_start: bool,
    },
    Cancelled,
    Failed(String),
    ChooseAgain {
        message: String,
        prepared: PreparedSave,
    },
}

fn after_download_copy_start(
    result: Result<(), String>,
    preserve_source: impl FnOnce() -> PreparedSave,
) -> SaveJobPoll {
    match result {
        Ok(()) => SaveJobPoll::Pending,
        Err(message) => SaveJobPoll::ChooseAgain {
            message,
            prepared: preserve_source(),
        },
    }
}

impl SaveVideoJob {
    fn download(
        parent: &gtk::ApplicationWindow,
        mut prepared: PreparedSave,
        target: PathBuf,
    ) -> Result<Self, BeginSaveError> {
        match fs::symlink_metadata(&target) {
            Ok(_) => {
                return Err(BeginSaveError {
                    message: "A file already exists there; choose another name".to_owned(),
                    prepared,
                    choose_again: true,
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(BeginSaveError {
                    message: format!("Could not inspect that destination: {error}"),
                    prepared,
                    choose_again: false,
                });
            }
        }

        let Some(parent_directory) = target.parent() else {
            return Err(BeginSaveError {
                message: "Choose a destination inside a local folder".to_owned(),
                prepared,
                choose_again: true,
            });
        };
        let staging = match tempfile::Builder::new()
            .prefix(".ok-player-save-download-")
            .tempdir_in(parent_directory)
        {
            Ok(staging) => staging,
            Err(error) => {
                return Err(BeginSaveError {
                    message: format!("Could not prepare the destination folder: {error}"),
                    prepared,
                    choose_again: false,
                });
            }
        };
        let download_target =
            match okp_core::media_download::DownloadTarget::new(staging.path(), "media") {
                Ok(target) => target,
                Err(error) => {
                    return Err(BeginSaveError {
                        message: format!("Could not prepare the video download: {error}"),
                        prepared,
                        choose_again: false,
                    });
                }
            };
        let mut request = match MediaDownloadRequest::public_vod(
            prepared.snapshot.original_url.clone(),
            download_target,
            DownloadPurpose::UserSave,
            DownloadContainer::Matroska,
            EXPLICIT_SAVE_MAX_BYTES,
        ) {
            Ok(request) => request,
            Err(error) => {
                return Err(BeginSaveError {
                    message: format!("This video cannot be saved: {error}"),
                    prepared,
                    choose_again: false,
                });
            }
        };
        request.format_selector = prepared.snapshot.format_selector.clone();
        // The session's yt-dlp worker; the bare name is looked up on PATH, as URL
        // playback does. The shell polls it on its own timer.
        let download = match MediaDownloadJob::start(
            DownloadJobId(1),
            request,
            PathBuf::from(okp_core::youtube_open::YOUTUBE_RESOLVER),
            Arc::new(|| {}),
        ) {
            Ok(download) => download,
            Err(error) => {
                eprintln!("Could not start the media download worker: {error}");
                return Err(BeginSaveError {
                    message: "The media download worker could not be started.".to_owned(),
                    prepared,
                    choose_again: false,
                });
            }
        };
        prepared.source_guard = Some(Arc::new(SaveSourceGuard::DownloadStaging {
            _directory: staging,
        }));
        let progress = SaveProgressDialog::new(parent, &prepared.snapshot.title);
        Ok(Self {
            snapshot: prepared.snapshot,
            source_guard: prepared.source_guard,
            target,
            work: SaveJobWork::Downloading { download },
            progress,
            finalizing: false,
            cancel_requested: false,
        })
    }

    fn copy(
        parent: &gtk::ApplicationWindow,
        prepared: PreparedSave,
        request: SaveExportRequest,
    ) -> Result<Self, (String, PreparedSave)> {
        let progress = SaveProgressDialog::new(parent, &prepared.snapshot.title);
        let mut job = Self {
            snapshot: prepared.snapshot.clone(),
            source_guard: prepared.source_guard,
            target: request.target.clone(),
            work: SaveJobWork::Idle,
            progress,
            finalizing: false,
            cancel_requested: false,
        };
        if let Err(error) = job.begin_copy(request) {
            let prepared = PreparedSave {
                snapshot: job.snapshot.clone(),
                source_guard: job.source_guard.take(),
            };
            return Err((error, prepared));
        }
        Ok(job)
    }

    fn begin_copy(&mut self, request: SaveExportRequest) -> Result<(), String> {
        let (sender, receiver) = mpsc::channel();
        let cancellation = SaveExportCancellation::default();
        let worker_cancellation = cancellation.clone();
        // Keep the source pinned until the copy actually returns, even if the
        // GTK owner closes while a filesystem operation is still in flight.
        let source_guard = self.source_guard.clone();
        let worker = thread::Builder::new()
            .name("okp-save-video-copy".to_owned())
            .spawn(move || {
                let _source_guard = source_guard;
                let progress_sender = sender.clone();
                let result = export_saved_video(request, &worker_cancellation, move |progress| {
                    let _ = progress_sender.send(CopyEvent::Progress(progress));
                });
                let _ = sender.send(CopyEvent::Terminal(result));
            })
            .map_err(|error| format!("Could not start the video copy: {error}"))?;
        self.progress
            .update(SaveProgressStage::Copying { fraction: 0.0 });
        self.work = SaveJobWork::Copying {
            cancellation,
            receiver,
            worker: Some(worker),
        };
        Ok(())
    }

    fn cancel(&mut self) {
        self.cancel_requested = true;
        let requested = match &mut self.work {
            SaveJobWork::Downloading { download } => download.cancel(),
            SaveJobWork::Copying { cancellation, .. } => {
                cancellation.cancel();
                true
            }
            SaveJobWork::Idle => false,
        };
        if requested {
            self.progress.update(SaveProgressStage::Canceling);
            self.progress.set_cancel_sensitive(false);
        }
    }

    fn poll(&mut self) -> SaveJobPoll {
        let work = std::mem::replace(&mut self.work, SaveJobWork::Idle);
        match work {
            SaveJobWork::Downloading { mut download } => {
                let job_id = download.job_id();
                let mut terminal = None;
                for event in download.drain_events() {
                    match event {
                        MediaDownloadEvent::Started { .. } => {}
                        MediaDownloadEvent::Progress(progress) if progress.job_id == job_id => {
                            let percent = progress.percent();
                            self.finalizing = percent == Some(100);
                            self.progress.update(if self.finalizing {
                                SaveProgressStage::Finalizing
                            } else {
                                SaveProgressStage::Downloading { percent }
                            });
                        }
                        MediaDownloadEvent::Progress(_) => {}
                        MediaDownloadEvent::Terminal {
                            job_id: completed,
                            outcome,
                        } if completed == job_id => terminal = Some(outcome),
                        MediaDownloadEvent::Terminal { .. } => {}
                    }
                }
                let Some(outcome) = terminal else {
                    if self.finalizing {
                        self.progress.update(SaveProgressStage::Finalizing);
                    }
                    self.work = SaveJobWork::Downloading { download };
                    return SaveJobPoll::Pending;
                };
                download.shutdown();
                match outcome {
                    MediaDownloadOutcome::Completed(media) => {
                        if self.cancel_requested {
                            return SaveJobPoll::Cancelled;
                        }
                        self.snapshot.media = SaveMediaPlan::ReadyCache {
                            source: media.path.clone(),
                            extension: media.extension.clone(),
                        };
                        let chosen_extension = self
                            .target
                            .extension()
                            .and_then(|extension| extension.to_str());
                        if !chosen_extension
                            .is_some_and(|chosen| chosen.eq_ignore_ascii_case(&media.extension))
                        {
                            return SaveJobPoll::ChooseAgain {
                                message: format!(
                                    "The completed video is .{}; choose a matching name",
                                    media.extension
                                ),
                                prepared: self.take_prepared(),
                            };
                        }
                        let request = SaveExportRequest::new(
                            self.snapshot.original_url.clone(),
                            media.path,
                            self.target.clone(),
                        );
                        after_download_copy_start(self.begin_copy(request), || self.take_prepared())
                    }
                    MediaDownloadOutcome::Cancelled => SaveJobPoll::Cancelled,
                    MediaDownloadOutcome::Rejected(reason) => {
                        SaveJobPoll::Failed(format!("This video cannot be saved: {reason}"))
                    }
                    MediaDownloadOutcome::Failed { message } => SaveJobPoll::Failed(message),
                }
            }
            SaveJobWork::Copying {
                cancellation,
                receiver,
                mut worker,
            } => {
                // Join before draining when the writer has finished. Checking completion
                // after a drain can race its final send and incorrectly report failure.
                let finished = worker.as_ref().is_some_and(|worker| worker.is_finished());
                if finished && let Some(worker) = worker.take() {
                    let _ = worker.join();
                }
                let mut terminal = None;
                for event in receiver.try_iter() {
                    match event {
                        CopyEvent::Progress(progress) => {
                            self.progress.update(SaveProgressStage::Copying {
                                fraction: progress.fraction(),
                            });
                        }
                        CopyEvent::Terminal(result) => terminal = Some(result),
                    }
                }
                if let Some(result) = terminal {
                    if let Some(worker) = worker.take() {
                        let _ = worker.join();
                    }
                    return match result {
                        Ok(video) => SaveJobPoll::Saved {
                            video,
                            private_at_start: self.snapshot.private_at_start,
                        },
                        Err(SaveExportError::Cancelled) => SaveJobPoll::Cancelled,
                        Err(SaveExportError::DestinationExists) => SaveJobPoll::ChooseAgain {
                            message: "A file appeared there; choose another name".to_owned(),
                            prepared: self.take_prepared(),
                        },
                        Err(error) => {
                            eprintln!("Save video copy failed: {error}");
                            SaveJobPoll::Failed(error.user_message().to_owned())
                        }
                    };
                }
                if finished {
                    return SaveJobPoll::Failed("The video copy stopped unexpectedly".to_owned());
                }
                self.work = SaveJobWork::Copying {
                    cancellation,
                    receiver,
                    worker,
                };
                SaveJobPoll::Pending
            }
            SaveJobWork::Idle => {
                SaveJobPoll::Failed("The video save stopped unexpectedly".to_owned())
            }
        }
    }

    fn take_prepared(&mut self) -> PreparedSave {
        PreparedSave {
            snapshot: self.snapshot.clone(),
            source_guard: self.source_guard.take(),
        }
    }
}

impl Drop for SaveVideoJob {
    fn drop(&mut self) {
        match std::mem::replace(&mut self.work, SaveJobWork::Idle) {
            SaveJobWork::Downloading { mut download } => {
                download.cancel();
                download.shutdown();
            }
            SaveJobWork::Copying {
                cancellation,
                worker,
                ..
            } => cancel_copy_on_shutdown(cancellation, worker),
            SaveJobWork::Idle => {}
        }
    }
}

fn cancel_copy_on_shutdown(cancellation: SaveExportCancellation, worker: Option<JoinHandle<()>>) {
    cancellation.cancel();
    // Cancellation is cooperative: blocked filesystem I/O cannot be joined
    // on the GTK thread. The copy owns its source guard and partial file until
    // it returns, so releasing the handle does not release those resources.
    drop(worker);
}

#[allow(deprecated)]
fn activate_save_job(
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
    job: SaveVideoJob,
) {
    let job = Rc::new(RefCell::new(job));
    let cancel_job = Rc::downgrade(&job);
    job.borrow()
        .progress
        .dialog
        .connect_response(move |_, response| {
            if response == gtk::ResponseType::Cancel
                && let Some(job) = cancel_job.upgrade()
            {
                job.borrow_mut().cancel();
            }
        });
    let close_job = Rc::downgrade(&job);
    job.borrow()
        .progress
        .dialog
        .connect_close_request(move |_| {
            if let Some(job) = close_job.upgrade()
                && let Ok(mut job) = job.try_borrow_mut()
                && !matches!(job.work, SaveJobWork::Idle)
            {
                job.cancel();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    job.borrow().progress.present();
    state.borrow_mut().save_video.active = Some(Rc::clone(&job));

    let parent = parent.clone();
    let weak_job = Rc::downgrade(&job);
    let weak_state = Rc::downgrade(&state);
    glib::timeout_add_local(SAVE_JOB_POLL_INTERVAL, move || {
        let (Some(job), Some(state)) = (weak_job.upgrade(), weak_state.upgrade()) else {
            return glib::ControlFlow::Break;
        };
        let outcome = job.borrow_mut().poll();
        if matches!(outcome, SaveJobPoll::Pending) {
            return glib::ControlFlow::Continue;
        }

        let dialog = job.borrow().progress.dialog.clone();
        dialog.close();
        {
            let mut player = state.borrow_mut();
            if player
                .save_video
                .active
                .as_ref()
                .is_some_and(|active| Rc::ptr_eq(active, &job))
            {
                player.save_video.active = None;
            }
        }

        match outcome {
            SaveJobPoll::Pending => unreachable!(),
            SaveJobPoll::Saved {
                video,
                private_at_start,
            } => {
                let result = {
                    let mut player = state.borrow_mut();
                    let private_at_completion = player.private_session;
                    player.save_video.store.record_completed(
                        &video,
                        unix_now_for_save(),
                        private_at_start,
                        private_at_completion,
                    )
                };
                match result {
                    Ok(_) => save_video_notice(
                        &status_toast,
                        &format!(
                            "Video saved to {}",
                            video
                                .path
                                .file_name()
                                .and_then(|name| name.to_str())
                                .unwrap_or("the chosen destination")
                        ),
                    ),
                    Err(error) => {
                        eprintln!("Video saved but saved-path state could not be written: {error}");
                        save_video_notice(
                            &status_toast,
                            "Video saved, but its location could not be remembered",
                        );
                    }
                }
            }
            SaveJobPoll::Cancelled => save_video_notice(&status_toast, "Save canceled"),
            SaveJobPoll::Failed(message) => save_video_notice(&status_toast, &message),
            SaveJobPoll::ChooseAgain { message, prepared } => {
                save_video_notice(&status_toast, &message);
                open_prepared_save_picker(
                    &parent,
                    Rc::clone(&state),
                    Rc::clone(&status_toast),
                    prepared,
                );
            }
        }
        glib::ControlFlow::Break
    });
}

pub(crate) fn shutdown_save_video(state: &Rc<RefCell<PlayerState>>) -> Option<JoinHandle<()>> {
    let active = {
        let mut player = state.borrow_mut();
        player.save_video.picker_open = false;
        player.save_video.closing = true;
        player.save_video.active.take()
    };
    if let Some(active) = active
        && let Ok(mut job) = active.try_borrow_mut()
    {
        job.cancel();
        let work = std::mem::replace(&mut job.work, SaveJobWork::Idle);
        if let SaveJobWork::Copying { worker, .. } = work {
            return worker;
        }
        job.work = work;
    }
    None
}

pub(crate) fn finish_after_save_shutdown(
    application: &impl IsA<gtk::gio::Application>,
    worker: Option<JoinHandle<()>>,
    finish: impl FnOnce() + 'static,
) {
    let Some(worker) = worker else {
        glib::idle_add_local_once(finish);
        return;
    };
    // Keep the loop alive briefly after its last window closes so normal I/O
    // can observe cancellation and remove its owned partial before app.quit().
    let hold = application.hold();
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut worker = Some(worker);
    let mut finish = Some(finish);
    let mut hold = Some(hold);
    glib::timeout_add_local(Duration::from_millis(10), move || {
        let completed = worker.as_ref().is_some_and(|worker| worker.is_finished());
        if !completed && Instant::now() < deadline {
            return glib::ControlFlow::Continue;
        }
        if completed {
            if let Some(worker) = worker.take() {
                let _ = worker.join();
            }
        } else {
            // A blocked kernel operation cannot be cancelled safely in-process.
            // App exit stays bounded; crash/forced-exit cleanup is best effort.
            eprintln!("Save copy did not stop within its shutdown grace period");
            drop(worker.take());
        }
        if let Some(finish) = finish.take() {
            finish();
        }
        drop(hold.take());
        glib::ControlFlow::Break
    });
}

fn unix_now_for_save() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SaveProgressStage {
    Downloading { percent: Option<u8> },
    Finalizing,
    Copying { fraction: f64 },
    Canceling,
}

impl SaveProgressStage {
    fn label(self) -> String {
        match self {
            Self::Downloading {
                percent: Some(percent),
            } => format!("Downloading video… {percent}%"),
            Self::Downloading { percent: None } => "Downloading video…".to_owned(),
            Self::Finalizing => "Finalizing video and audio…".to_owned(),
            Self::Copying { fraction } => {
                format!("Copying to destination… {:.0}%", fraction * 100.0)
            }
            Self::Canceling => "Canceling save…".to_owned(),
        }
    }

    fn fraction(self) -> Option<f64> {
        match self {
            Self::Downloading {
                percent: Some(percent),
            } => Some(f64::from(percent) / 100.0),
            Self::Copying { fraction } => Some(fraction.clamp(0.0, 1.0)),
            Self::Downloading { percent: None } | Self::Finalizing | Self::Canceling => None,
        }
    }
}

#[allow(deprecated)]
struct SaveProgressDialog {
    dialog: gtk::Dialog,
    status: gtk::Label,
    progress: gtk::ProgressBar,
}

#[allow(deprecated)]
impl SaveProgressDialog {
    #[allow(deprecated)]
    fn new(parent: &gtk::ApplicationWindow, title: &str) -> Self {
        let dialog = gtk::Dialog::builder()
            .title("Save video")
            .transient_for(parent)
            .modal(false)
            .build();
        dialog.set_decorated(false);
        dialog.add_css_class("okp-command-dialog");
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);

        let content = dialog.content_area();
        content.set_spacing(10);
        content.set_margin_top(14);
        content.set_margin_end(14);
        content.set_margin_bottom(14);
        content.set_margin_start(14);
        content.append(&command_dialog_title("Save video"));

        let file = gtk::Label::new(Some(title));
        file.add_css_class("okp-info-label");
        file.set_xalign(0.0);
        file.set_wrap(true);
        file.set_max_width_chars(52);
        content.append(&file);

        let status = gtk::Label::new(None);
        status.add_css_class("okp-info-label");
        status.set_xalign(0.0);
        content.append(&status);

        let progress = gtk::ProgressBar::new();
        progress.set_show_text(false);
        content.append(&progress);

        let view = Self {
            dialog,
            status,
            progress,
        };
        view.update(SaveProgressStage::Downloading { percent: None });
        view
    }

    fn update(&self, stage: SaveProgressStage) {
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!("interaction: save-video-stage={}", stage.label());
        }
        self.status.set_text(&stage.label());
        if let Some(fraction) = stage.fraction() {
            self.progress.set_fraction(fraction);
        } else {
            self.progress.pulse();
        }
    }

    fn set_cancel_sensitive(&self, sensitive: bool) {
        if let Some(button) = self.dialog.widget_for_response(gtk::ResponseType::Cancel) {
            button.set_sensitive(sensitive);
        }
    }

    fn present(&self) {
        self.dialog.present();
    }
}

pub(crate) fn open_save_destination_dialog(
    parent: &gtk::ApplicationWindow,
    snapshot: SaveVideoSnapshot,
    on_decision: impl FnOnce(SavePickerDecision) + 'static,
) {
    // Test-only: skip the picker and save into this folder under the suggested name.
    if let Some(dir) = env::var_os("OKP_SAVE_VIDEO_DESTINATION_DIR") {
        let path = PathBuf::from(dir).join(snapshot.suggested_filename());
        glib::idle_add_local_once(move || {
            on_decision(decide_after_picker(
                snapshot,
                SavePickerOutcome::Selected(path),
            ));
        });
        return;
    }
    let extension = snapshot.media.required_extension().to_owned();
    let dialog = gtk::FileDialog::builder()
        .title("Save video")
        .accept_label("Save")
        .initial_name(snapshot.suggested_filename())
        .modal(true)
        .build();
    let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
    let format_filter = gtk::FileFilter::new();
    format_filter.set_name(Some(&format!("{} video", extension.to_ascii_uppercase())));
    format_filter.add_pattern(&format!("*.{extension}"));
    filters.append(&format_filter);
    dialog.set_filters(Some(&filters));
    dialog.set_default_filter(Some(&format_filter));

    dialog.save(
        Some(parent),
        None::<&gtk::gio::Cancellable>,
        move |result| {
            on_decision(decide_after_picker(
                snapshot,
                native_save_dialog_outcome(result),
            ));
        },
    );
}

pub(crate) fn native_save_dialog_outcome(
    result: Result<gtk::gio::File, glib::Error>,
) -> SavePickerOutcome {
    match result {
        Ok(file) => match file.path() {
            Some(path) => SavePickerOutcome::Selected(path),
            None => SavePickerOutcome::Failed(
                "file dialog selection is not a local filesystem path".to_owned(),
            ),
        },
        Err(error) if native_file_dialog_was_cancelled(&error) => SavePickerOutcome::Cancelled,
        Err(error) => SavePickerOutcome::Failed(error.to_string()),
    }
}

#[derive(Debug)]
pub(crate) struct SavedVideoStore {
    path: PathBuf,
    index: SavedVideoIndex,
}

impl Default for SavedVideoStore {
    fn default() -> Self {
        Self::open_path(saved_video_index_path())
    }
}

impl SavedVideoStore {
    fn open_path(path: PathBuf) -> Self {
        let index = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| SavedVideoIndex::load(&raw))
            .unwrap_or_default();
        Self { path, index }
    }

    #[cfg(test)]
    fn open_test(path: PathBuf) -> Self {
        Self::open_path(path)
    }

    pub(crate) fn record_completed(
        &mut self,
        saved: &SavedVideo,
        saved_at_unix: i64,
        private_at_start: bool,
        private_at_completion: bool,
    ) -> io::Result<bool> {
        if !should_persist_saved_mapping(private_at_start, private_at_completion) {
            return Ok(false);
        }
        let previous = self.index.clone();
        self.index.record(saved, saved_at_unix);
        if let Err(error) = self.save() {
            self.index = previous;
            return Err(error);
        }
        Ok(true)
    }

    fn save(&self) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(&self.index).map_err(io::Error::other)?;
        let temporary = self.path.with_extension("json.tmp");
        fs::write(&temporary, json)?;
        fs::rename(temporary, &self.path)
    }

    #[cfg(test)]
    fn saved_path(&self, original_url: &str) -> Option<&Path> {
        self.index.saved_path(original_url)
    }
}

fn saved_video_index_path() -> PathBuf {
    if let Some(state_home) = env::var_os("XDG_STATE_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(state_home).join("ok-player/saved-videos.json");
    }
    if let Some(home) = env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home).join(".local/state/ok-player/saved-videos.json");
    }
    PathBuf::from("ok-player-saved-videos.json")
}

#[cfg(test)]
pub(crate) static SAVE_SHUTDOWN_CONTEXT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_save_title_precedes_stale_history_with_snapshot_fallbacks() {
        assert_eq!(
            save_video_title(None, Some("Current title".into()), Some("Old title".into())),
            "Current title"
        );
        assert_eq!(
            save_video_title(
                Some("Selected row".into()),
                None,
                Some("Stored title".into())
            ),
            "Selected row"
        );
        assert_eq!(
            save_video_title(None, Some(" ".into()), Some("Stored title".into())),
            "Stored title"
        );
    }

    #[test]
    fn copy_shutdown_returns_while_blocked_worker_retains_owned_source() {
        let staging = tempfile::tempdir().unwrap();
        let source = staging.path().join("completed.mkv");
        fs::write(&source, b"completed media").unwrap();
        let source_guard = Arc::new(SaveSourceGuard::DownloadStaging {
            _directory: staging,
        });
        let cancellation = SaveExportCancellation::default();
        let observed_cancellation = cancellation.clone();
        let (release, blocked) = mpsc::channel();
        let (finished, completion) = mpsc::channel();
        let copy_guard = Arc::clone(&source_guard);
        let worker = thread::spawn(move || {
            blocked.recv().unwrap();
            drop(copy_guard);
            finished.send(()).unwrap();
        });
        let (returned, returned_receiver) = mpsc::channel();
        let shutdown = thread::spawn(move || {
            cancel_copy_on_shutdown(cancellation, Some(worker));
            drop(source_guard);
            returned.send(()).unwrap();
        });
        let returned_before_release = returned_receiver
            .recv_timeout(Duration::from_millis(500))
            .is_ok();
        let source_survived = source.exists();
        let was_cancelled = observed_cancellation.is_cancelled();
        release.send(()).unwrap();
        completion.recv_timeout(Duration::from_secs(2)).unwrap();
        shutdown.join().unwrap();
        assert!(
            returned_before_release,
            "shutdown must not join blocked filesystem I/O"
        );
        assert!(was_cancelled);
        assert!(
            source_survived,
            "copy retains source ownership until it returns"
        );
        assert!(!source.exists(), "copy completion releases owned staging");
    }

    #[test]
    fn normal_application_shutdown_waits_for_owned_partial_cleanup() {
        let _serial = SAVE_SHUTDOWN_CONTEXT_TEST_LOCK.lock().unwrap();
        let context = glib::MainContext::default();
        let _context_guard = context.acquire().unwrap();
        let main_loop = glib::MainLoop::new(Some(&context), false);
        let application = gtk::gio::Application::new(None, gtk::gio::ApplicationFlags::NON_UNIQUE);
        let staging = tempfile::tempdir().unwrap();
        let source = staging.path().join("completed.mkv");
        fs::write(&source, b"completed media").unwrap();
        let destination = tempfile::tempdir().unwrap();
        let target = destination.path().join("saved.mkv");
        let cancellation = SaveExportCancellation::default();
        let worker_cancellation = cancellation.clone();
        let (started, ready) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let worker = thread::spawn(move || {
            let _source_guard = staging;
            let result = export_saved_video(
                SaveExportRequest::new("https://example.com/video", source, target),
                &worker_cancellation,
                |_| {
                    started.send(()).unwrap();
                    resume.recv().unwrap();
                },
            );
            assert!(matches!(result, Err(SaveExportError::Cancelled)));
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(fs::read_dir(destination.path()).unwrap().count(), 1);
        cancellation.cancel();
        let quit_loop = main_loop.clone();
        finish_after_save_shutdown(&application, Some(worker), move || quit_loop.quit());
        release.send(()).unwrap();
        main_loop.run();
        assert_eq!(fs::read_dir(destination.path()).unwrap().count(), 0);
    }

    #[test]
    fn completed_download_survives_copy_start_failure_and_retries_without_download() {
        let destination = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir().unwrap();
        let source = staging.path().join("completed.mkv");
        fs::write(&source, b"completed downloaded media").unwrap();
        let prepared = PreparedSave {
            snapshot: Box::new(SaveVideoSnapshot {
                original_url: "https://example.com/video".to_owned(),
                title: "Completed video".to_owned(),
                format_selector: None,
                private_at_start: false,
                media: SaveMediaPlan::ReadyCache {
                    source: source.clone(),
                    extension: "mkv".to_owned(),
                },
            }),
            source_guard: Some(Arc::new(SaveSourceGuard::DownloadStaging {
                _directory: staging,
            })),
        };
        let outcome =
            after_download_copy_start(Err("injected thread spawn failure".to_owned()), || prepared);
        let SaveJobPoll::ChooseAgain { message, prepared } = outcome else {
            panic!("the completed source must remain available for destination retry");
        };
        assert!(message.contains("injected thread spawn failure"));
        assert_eq!(fs::read(&source).unwrap(), b"completed downloaded media");
        let target = destination.path().join("saved.mkv");
        let decision = decide_after_picker(
            (*prepared.snapshot).clone(),
            SavePickerOutcome::Selected(target.clone()),
        );
        let SavePickerDecision::ExportReady { request, .. } = decision else {
            panic!("retry must copy the completed source without another download");
        };
        export_saved_video(request, &SaveExportCancellation::default(), |_| {}).unwrap();
        drop(prepared);
        assert!(
            !source.exists(),
            "staging is cleaned when the retry completes"
        );
        assert_eq!(fs::read(target).unwrap(), b"completed downloaded media");
    }

    #[test]
    fn native_picker_distinguishes_local_selection_cancel_and_failure() {
        assert_eq!(
            native_save_dialog_outcome(Ok(gtk::gio::File::for_path("/videos/chosen.mkv"))),
            SavePickerOutcome::Selected(PathBuf::from("/videos/chosen.mkv"))
        );
        for error in [
            glib::Error::new(gtk::DialogError::Cancelled, "cancelled"),
            glib::Error::new(gtk::DialogError::Dismissed, "dismissed"),
            glib::Error::new(gtk::gio::IOErrorEnum::Cancelled, "cancelled"),
        ] {
            assert_eq!(
                native_save_dialog_outcome(Err(error)),
                SavePickerOutcome::Cancelled
            );
        }
        assert!(matches!(
            native_save_dialog_outcome(Err(glib::Error::new(
                gtk::gio::IOErrorEnum::Failed,
                "portal unavailable"
            ))),
            SavePickerOutcome::Failed(error) if error.contains("portal unavailable")
        ));
    }

    #[test]
    fn progress_copy_and_finalization_stages_have_honest_labels() {
        assert_eq!(
            SaveProgressStage::Downloading { percent: Some(37) }.label(),
            "Downloading video… 37%"
        );
        assert_eq!(
            SaveProgressStage::Finalizing.label(),
            "Finalizing video and audio…"
        );
        assert_eq!(
            SaveProgressStage::Copying { fraction: 0.625 }.label(),
            "Copying to destination… 62%"
        );
        assert_eq!(
            SaveProgressStage::Copying { fraction: 2.0 }.fraction(),
            Some(1.0)
        );
        assert_eq!(SaveProgressStage::Canceling.fraction(), None);
    }

    #[test]
    fn saved_video_store_round_trips_url_to_completed_path() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("state/saved-videos.json");
        let url = "https://example.test/watch/794";
        let saved = SavedVideo {
            original_url: url.to_owned(),
            path: root.path().join("user/movie.mkv"),
            bytes: 42,
        };
        let mut store = SavedVideoStore::open_test(path.clone());

        assert!(
            store
                .record_completed(&saved, 1_700_000_794, false, false)
                .unwrap()
        );
        let reopened = SavedVideoStore::open_test(path);

        assert_eq!(reopened.saved_path(url), Some(saved.path.as_path()));
        assert_eq!(reopened.saved_path(saved.path.to_str().unwrap()), None);
    }

    #[test]
    fn failed_store_write_rolls_back_in_memory_mapping() {
        let root = tempfile::tempdir().unwrap();
        let unwritable = root.path().join("not-a-directory");
        fs::write(&unwritable, b"file").unwrap();
        let mut store = SavedVideoStore::open_test(unwritable.join("saved-videos.json"));
        let saved = SavedVideo {
            original_url: "https://example.test/watch/794".to_owned(),
            path: root.path().join("movie.mkv"),
            bytes: 42,
        };

        assert!(store.record_completed(&saved, 1, false, false).is_err());
        assert_eq!(store.saved_path(&saved.original_url), None);
    }

    #[test]
    fn explicit_private_save_keeps_the_file_but_writes_no_url_mapping() {
        let root = tempfile::tempdir().unwrap();
        let state_path = root.path().join("state/saved-videos.json");
        let output = root.path().join("chosen/movie.mkv");
        fs::create_dir_all(output.parent().unwrap()).unwrap();
        fs::write(&output, b"completed public video").unwrap();
        let saved = SavedVideo {
            original_url: "https://example.test/watch/794".to_owned(),
            path: output.clone(),
            bytes: fs::metadata(&output).unwrap().len(),
        };
        let mut store = SavedVideoStore::open_test(state_path.clone());

        assert!(
            !store
                .record_completed(&saved, 1_700_000_794, true, false)
                .unwrap()
        );

        assert_eq!(fs::read(&output).unwrap(), b"completed public video");
        assert!(!state_path.exists());
        assert_eq!(store.saved_path(&saved.original_url), None);
    }

    #[test]
    fn private_toggle_during_save_suppresses_the_pending_url_mapping() {
        let root = tempfile::tempdir().unwrap();
        let state_path = root.path().join("state/saved-videos.json");
        let saved = SavedVideo {
            original_url: "https://example.test/watch/794".to_owned(),
            path: root.path().join("movie.mkv"),
            bytes: 42,
        };
        let mut store = SavedVideoStore::open_test(state_path.clone());

        assert!(
            !store
                .record_completed(&saved, 1_700_000_794, false, true)
                .unwrap()
        );

        assert!(!state_path.exists());
        assert_eq!(store.saved_path(&saved.original_url), None);
    }
}
