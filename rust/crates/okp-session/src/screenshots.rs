//! Portable screenshot capture lifecycle, staging/publication coordination,
//! and persisted screenshot settings projection.
//!
//! [`SessionScreenshots`] is also the shell-facing coordinator for a shell that drives
//! its own engine (Linux GTK): the shell starts a capture, drives [`SessionScreenshots::poll`]
//! on its own tick with a closure that sends libmpv's `screenshot-raw`, routes the
//! engine's replies back, and presents the [`ScreenshotEvent`]s (toast, clipboard). The
//! session owns staging, freshness checks, encoding and the never-overwriting publication.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;

use okp_core::screenshot::{
    SavedCaptureContext, SavedCaptureTarget, SavedCaptureValidity, ScreenshotMode,
    cancel_saved_capture_if_stale, default_screenshot_dir, destination_error,
    prepare_clipboard_capture, prepare_saved_capture, publish_saved_capture,
    remove_temporary_capture, resolve_screenshot_dir, saved_capture_validity, toast_display_path,
    validate_capture_output, write_encoded_capture,
};
use okp_core::settings::ScreenshotFormat;
use okp_core::settings_store::SettingsStore;
use okp_mpv::{RawScreenshot, error_description};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;

/// Distinct high-bit range for screenshot async command userdata so libmpv
/// `CommandReply` ids never collide with `SessionMachine` request ids.
const SCREENSHOT_REQUEST_ID_BASE: u64 = 1_u64 << 62;

/// `{"screenshot":{"action":{...}}}` inside a command envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ScreenshotAction {
    /// Save a clean decoded video frame (no subtitles, no UI chrome).
    SaveClean {},
    /// Save a video frame with rendered subtitles (no UI chrome).
    SaveWithSubtitles {},
    /// Capture a clean decoded video frame into private staging for clipboard copy.
    CopyFrame {},
    /// Acknowledge that the shell finished copying (or failed to copy) a staged
    /// clipboard capture so the session removes its temporary file immediately.
    ConsumeClipboard { request_id: u64 },
    /// Persist screenshot format and/or save folder settings.
    SetSettings {
        #[serde(default)]
        format: Option<ScreenshotFormat>,
        #[serde(default)]
        directory: Option<String>,
        #[serde(default)]
        reset_directory: bool,
    },
}

/// The answer to a `screenshot` command inside `{"result":{"screenshot":{"result":{...}}}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ScreenshotActionResult {
    /// Asynchronous capture preparation started; outcomes arrive via `Event::Screenshot`.
    Started { request_id: u64 },
    /// Settings update or clipboard cleanup completed synchronously.
    Done { settings: ScreenshotSettingsView },
    /// Refused synchronously (idle, audio-only source, invalid path, or write failure).
    Unavailable { message: String },
}

/// One selectable screenshot format exposed in Settings → Video.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenshotFormatOption {
    pub format: ScreenshotFormat,
    pub label: String,
    pub extension: String,
}

/// Projected screenshot preferences returned by `Query::ScreenshotSettings {}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenshotSettingsView {
    pub format: ScreenshotFormat,
    pub available_formats: Vec<ScreenshotFormatOption>,
    pub configured_directory: Option<String>,
    pub effective_directory: String,
    pub default_directory: String,
    pub can_reset_directory: bool,
}

impl ScreenshotSettingsView {
    #[must_use]
    pub fn from_store(store: Option<&SettingsStore>) -> Self {
        Self::from_store_with_default(store, &default_screenshot_dir())
    }

    #[must_use]
    pub fn from_store_with_default(store: Option<&SettingsStore>, default_dir: &Path) -> Self {
        let format = store.map_or(ScreenshotFormat::Png, SettingsStore::screenshot_format);
        let configured = store.and_then(SettingsStore::screenshot_directory);
        let effective = resolve_screenshot_dir(configured.as_deref(), default_dir);
        Self {
            format,
            available_formats: ScreenshotFormat::ALL
                .into_iter()
                .map(|item| ScreenshotFormatOption {
                    format: item,
                    label: item.label().to_owned(),
                    extension: item.extension().to_owned(),
                })
                .collect(),
            configured_directory: configured
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            effective_directory: effective.to_string_lossy().into_owned(),
            default_directory: default_dir.to_string_lossy().into_owned(),
            can_reset_directory: configured.is_some(),
        }
    }
}

/// Asynchronous screenshot lifecycle events inside `Event::Screenshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ScreenshotEvent {
    /// libmpv accepted the screenshot command; the shell should service its
    /// render update so `vo=libmpv` completes paused captures promptly.
    CaptureDispatched { request_id: u64 },
    /// Saved screenshot validated and atomically published to `path` (never overwriting).
    /// Read the exact file with [`ScreenshotEvent::file_path`]: a folder that is not
    /// valid UTF-8 keeps its bytes in `path_bytes` ([`crate::wire_path`]).
    Saved {
        request_id: u64,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path_bytes: Option<Vec<u8>>,
        display_path: String,
        mode: ScreenshotMode,
        format: ScreenshotFormat,
    },
    /// Clean clipboard frame captured and validated at staged `path`
    /// ([`ScreenshotEvent::file_path`] gives the exact file).
    /// Shell must load into the system pasteboard and dispatch `ConsumeClipboard`.
    ClipboardReady {
        request_id: u64,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path_bytes: Option<Vec<u8>>,
    },
    /// Capture canceled because media changed, seeked, or drifted before dispatch.
    Canceled { request_id: u64, message: String },
    /// Preparation, capture, validation, or publication failed explicitly.
    Failed { request_id: u64, message: String },
    /// Persisted screenshot format or save folder changed.
    SettingsChanged {},
}

impl ScreenshotEvent {
    /// The exact file a `Saved` or `ClipboardReady` event names, even when its path
    /// is not valid UTF-8; `None` for every other event.
    #[must_use]
    pub fn file_path(&self) -> Option<PathBuf> {
        match self {
            Self::Saved {
                path, path_bytes, ..
            }
            | Self::ClipboardReady {
                path, path_bytes, ..
            } => Some(crate::wire_path::decode(path, path_bytes.as_deref())),
            _ => None,
        }
    }
}

/// Called from a worker thread when a background step finished and [`SessionScreenshots::poll`]
/// has news. A shell that polls on its own tick can pass a no-op.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug)]
struct ClipboardCaptureTarget {
    temp_path: PathBuf,
    request_context: SavedCaptureContext,
}

#[derive(Debug)]
enum PendingEngineCapture {
    Saved(SavedCaptureTarget),
    Clipboard(ClipboardCaptureTarget),
}

#[derive(Debug)]
enum WorkerResult {
    SavedPrepared {
        request_id: u64,
        result: Result<SavedCaptureTarget, String>,
    },
    ClipboardPrepared {
        request_id: u64,
        result: Result<ClipboardCaptureTarget, String>,
    },
    SavedPublished {
        request_id: u64,
        mode: ScreenshotMode,
        format: ScreenshotFormat,
        result: Result<PathBuf, String>,
    },
    ClipboardValidated {
        request_id: u64,
        path: PathBuf,
        result: Result<(), String>,
    },
}

/// Coordinates off-thread screenshot preparation, stale-frame validation,
/// libmpv async dispatch/reply correlation, atomic publication, and clipboard
/// staging cleanup.
pub struct SessionScreenshots {
    waker: Waker,
    staging_root: Option<PathBuf>,
    next_id: AtomicU64,
    sender: mpsc::Sender<WorkerResult>,
    receiver: mpsc::Receiver<WorkerResult>,
    pending_engine: HashMap<u64, PendingEngineCapture>,
    ready_clipboard: HashMap<u64, PathBuf>,
}

impl SessionScreenshots {
    /// A coordinator staging captures under `staging_root` (`None`: the runtime or
    /// per-user temporary directory).
    #[must_use]
    pub fn new(waker: Waker, staging_root: Option<PathBuf>) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            waker,
            staging_root,
            next_id: AtomicU64::new(1),
            sender,
            receiver,
            pending_engine: HashMap::new(),
            ready_clipboard: HashMap::new(),
        }
    }

    fn allocate_request_id(&self) -> u64 {
        SCREENSHOT_REQUEST_ID_BASE + self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Start a saved screenshot of the current frame into `directory`; the outcome arrives
    /// through [`Self::poll`] as `Saved`, `Canceled` or `Failed` with the returned id.
    pub fn start_saved(
        &self,
        directory: PathBuf,
        media_path: Option<PathBuf>,
        request_context: SavedCaptureContext,
        format: ScreenshotFormat,
        mode: ScreenshotMode,
    ) -> u64 {
        let request_id = self.allocate_request_id();
        let sender = self.sender.clone();
        let waker = Arc::clone(&self.waker);
        let staging_root = self.staging_root.clone();
        thread::spawn(move || {
            let error_dir = directory.clone();
            let result = prepare_saved_capture(
                directory,
                staging_root.as_deref(),
                media_path,
                request_context,
                format,
                mode,
            )
            .map_err(|error| destination_error(&error_dir, error));
            let _ = sender.send(WorkerResult::SavedPrepared { request_id, result });
            waker();
        });
        request_id
    }

    /// Start a clean frame capture for the clipboard; the outcome arrives through
    /// [`Self::poll`] as `ClipboardReady`, `Canceled` or `Failed` with the returned id.
    pub fn start_clipboard(&self, request_context: SavedCaptureContext) -> u64 {
        let request_id = self.allocate_request_id();
        let sender = self.sender.clone();
        let waker = Arc::clone(&self.waker);
        let staging_root = self.staging_root.clone();
        thread::spawn(move || {
            let result = prepare_clipboard_capture(staging_root.as_deref())
                .map(|temp_path| ClipboardCaptureTarget {
                    temp_path,
                    request_context,
                })
                .map_err(|_| "Couldn't copy the frame".to_owned());
            let _ = sender.send(WorkerResult::ClipboardPrepared { request_id, result });
            waker();
        });
        request_id
    }

    pub(crate) fn poll(
        &mut self,
        engine: &dyn Engine,
        current_context: Option<SavedCaptureContext>,
    ) -> Vec<ScreenshotEvent> {
        self.poll_with(
            &mut |include_subtitles, request_id| {
                engine.screenshot_raw(include_subtitles, request_id)
            },
            current_context,
        )
    }

    /// Apply finished background steps. A prepared capture that is still fresh against
    /// `current_context` (`None`: nothing is loaded) is sent to the engine through
    /// `screenshot_raw(include_subtitles, request_id)`, which must issue libmpv's
    /// `screenshot-raw` with `request_id` as its reply userdata; its reply then goes to
    /// [`Self::handle_raw_screenshot_reply`] or [`Self::handle_command_reply`].
    pub fn poll_with(
        &mut self,
        screenshot_raw: &mut dyn FnMut(bool, u64) -> Result<(), String>,
        current_context: Option<SavedCaptureContext>,
    ) -> Vec<ScreenshotEvent> {
        let mut events = Vec::new();
        for item in self.receiver.try_iter().collect::<Vec<_>>() {
            match item {
                WorkerResult::SavedPrepared {
                    request_id,
                    result: Ok(target),
                } => {
                    let stale = match current_context {
                        Some(current) => cancel_saved_capture_if_stale(&target, current),
                        None => {
                            remove_temporary_capture(&target.temp_path);
                            Some(SavedCaptureValidity::SourceChanged)
                        }
                    };
                    if stale.is_some() {
                        events.push(ScreenshotEvent::Canceled {
                            request_id,
                            message: "Screenshot canceled".to_owned(),
                        });
                        continue;
                    }
                    let include_subtitles = target.mode.include_subtitles();
                    match screenshot_raw(include_subtitles, request_id) {
                        Ok(()) => {
                            self.pending_engine
                                .insert(request_id, PendingEngineCapture::Saved(target));
                            events.push(ScreenshotEvent::CaptureDispatched { request_id });
                        }
                        Err(_) => {
                            remove_temporary_capture(&target.temp_path);
                            events.push(ScreenshotEvent::Failed {
                                request_id,
                                message: "Screenshot failed".to_owned(),
                            });
                        }
                    }
                }
                WorkerResult::SavedPrepared {
                    request_id,
                    result: Err(message),
                } => {
                    events.push(ScreenshotEvent::Failed {
                        request_id,
                        message,
                    });
                }
                WorkerResult::ClipboardPrepared {
                    request_id,
                    result: Ok(target),
                } => {
                    let valid = current_context.is_some_and(|current| {
                        saved_capture_validity(target.request_context, current)
                            == SavedCaptureValidity::Valid
                    });
                    if !valid {
                        remove_temporary_capture(&target.temp_path);
                        events.push(ScreenshotEvent::Canceled {
                            request_id,
                            message: "Screenshot canceled".to_owned(),
                        });
                        continue;
                    }
                    match screenshot_raw(false, request_id) {
                        Ok(()) => {
                            self.pending_engine
                                .insert(request_id, PendingEngineCapture::Clipboard(target));
                            events.push(ScreenshotEvent::CaptureDispatched { request_id });
                        }
                        Err(_) => {
                            remove_temporary_capture(&target.temp_path);
                            events.push(ScreenshotEvent::Failed {
                                request_id,
                                message: "Couldn't copy the frame".to_owned(),
                            });
                        }
                    }
                }
                WorkerResult::ClipboardPrepared {
                    request_id,
                    result: Err(message),
                } => {
                    events.push(ScreenshotEvent::Failed {
                        request_id,
                        message,
                    });
                }
                WorkerResult::SavedPublished {
                    request_id,
                    mode,
                    format,
                    result: Ok(path),
                } => {
                    let display_path = toast_display_path(&path);
                    let (path, path_bytes) = crate::wire_path::encode(&path);
                    events.push(ScreenshotEvent::Saved {
                        request_id,
                        path,
                        path_bytes,
                        display_path,
                        mode,
                        format,
                    });
                }
                WorkerResult::SavedPublished {
                    request_id,
                    result: Err(message),
                    ..
                } => {
                    events.push(ScreenshotEvent::Failed {
                        request_id,
                        message,
                    });
                }
                WorkerResult::ClipboardValidated {
                    request_id,
                    path,
                    result: Ok(()),
                } => {
                    let (path_string, path_bytes) = crate::wire_path::encode(&path);
                    self.ready_clipboard.insert(request_id, path);
                    events.push(ScreenshotEvent::ClipboardReady {
                        request_id,
                        path: path_string,
                        path_bytes,
                    });
                }
                WorkerResult::ClipboardValidated {
                    request_id,
                    path,
                    result: Err(message),
                } => {
                    remove_temporary_capture(&path);
                    events.push(ScreenshotEvent::Failed {
                        request_id,
                        message,
                    });
                }
            }
        }
        events
    }

    /// Consume a libmpv `CommandReply` if `request_id` belongs to an in-flight
    /// screenshot. Successful `screenshot-raw` commands arrive as
    /// `MpvEvent::ScreenshotRawReply`; a plain `CommandReply` for a screenshot
    /// therefore indicates either a libmpv error (`error < 0`) or a missing pixel
    /// payload and fails explicitly so no capture hangs. `None` when the id is not a
    /// screenshot of this coordinator.
    pub fn handle_command_reply(
        &mut self,
        request_id: u64,
        error: i32,
        _current_context: Option<SavedCaptureContext>,
    ) -> Option<Option<ScreenshotEvent>> {
        let capture = self.pending_engine.remove(&request_id)?;
        let prefix = match &capture {
            PendingEngineCapture::Saved(target) => {
                remove_temporary_capture(&target.temp_path);
                "Screenshot failed"
            }
            PendingEngineCapture::Clipboard(target) => {
                remove_temporary_capture(&target.temp_path);
                "Couldn't copy the frame"
            }
        };
        let message = if error < 0 {
            let detail = error_description(error);
            format!("{prefix}: {detail}")
        } else {
            format!("{prefix}: missing raw frame data")
        };
        Some(Some(ScreenshotEvent::Failed {
            request_id,
            message,
        }))
    }

    /// Consume a libmpv `ScreenshotRawReply` carrying `bgr0` pixels for an
    /// in-flight screenshot. Validates capture freshness on the session thread,
    /// then encodes and publishes (or stages for clipboard) on a worker thread.
    /// `None` when the id is not a screenshot of this coordinator; `Some(None)` when the
    /// outcome follows through [`Self::poll_with`].
    pub fn handle_raw_screenshot_reply(
        &mut self,
        request_id: u64,
        frame: RawScreenshot,
        current_context: Option<SavedCaptureContext>,
    ) -> Option<Option<ScreenshotEvent>> {
        let capture = self.pending_engine.remove(&request_id)?;
        let sender = self.sender.clone();
        let waker = Arc::clone(&self.waker);
        match capture {
            PendingEngineCapture::Saved(target) => {
                let stale = match current_context {
                    Some(current) => cancel_saved_capture_if_stale(&target, current),
                    None => {
                        remove_temporary_capture(&target.temp_path);
                        Some(SavedCaptureValidity::SourceChanged)
                    }
                };
                if stale.is_some() {
                    return Some(Some(ScreenshotEvent::Canceled {
                        request_id,
                        message: "Screenshot canceled".to_owned(),
                    }));
                }
                let mode = target.mode;
                let format = target.format;
                let error_dir = target.directory.clone();
                thread::spawn(move || {
                    let result = write_encoded_capture(
                        &target.temp_path,
                        frame.width,
                        frame.height,
                        frame.stride,
                        &frame.bgr0,
                        format,
                    )
                    .and_then(|()| publish_saved_capture(target))
                    .map_err(|err| destination_error(&error_dir, err));
                    let _ = sender.send(WorkerResult::SavedPublished {
                        request_id,
                        mode,
                        format,
                        result,
                    });
                    waker();
                });
            }
            PendingEngineCapture::Clipboard(target) => {
                let valid = current_context.is_some_and(|current| {
                    saved_capture_validity(target.request_context, current)
                        == SavedCaptureValidity::Valid
                });
                if !valid {
                    remove_temporary_capture(&target.temp_path);
                    return Some(Some(ScreenshotEvent::Canceled {
                        request_id,
                        message: "Screenshot canceled".to_owned(),
                    }));
                }
                let path = target.temp_path;
                thread::spawn(move || {
                    let result = write_encoded_capture(
                        &path,
                        frame.width,
                        frame.height,
                        frame.stride,
                        &frame.bgr0,
                        ScreenshotFormat::Png,
                    )
                    .and_then(|()| validate_capture_output(&path))
                    .map_err(|_| {
                        remove_temporary_capture(&path);
                        "Couldn't copy the frame".to_owned()
                    });
                    let _ = sender.send(WorkerResult::ClipboardValidated {
                        request_id,
                        path,
                        result,
                    });
                    waker();
                });
            }
        }
        Some(None)
    }

    /// Remove the staged clipboard PNG once the shell has copied (or rejected) it.
    pub fn consume_clipboard(&mut self, request_id: u64) -> bool {
        if let Some(path) = self.ready_clipboard.remove(&request_id) {
            remove_temporary_capture(&path);
            true
        } else {
            false
        }
    }

    /// Clean up any in-flight or unconsumed staged temporary files on shutdown.
    pub fn shutdown(&mut self) {
        for (_, capture) in self.pending_engine.drain() {
            match capture {
                PendingEngineCapture::Saved(target) => remove_temporary_capture(&target.temp_path),
                PendingEngineCapture::Clipboard(target) => {
                    remove_temporary_capture(&target.temp_path)
                }
            }
        }
        for (_, path) in self.ready_clipboard.drain() {
            remove_temporary_capture(&path);
        }
        for item in self.receiver.try_iter() {
            match item {
                WorkerResult::SavedPrepared {
                    result: Ok(target), ..
                } => remove_temporary_capture(&target.temp_path),
                WorkerResult::ClipboardPrepared {
                    result: Ok(target), ..
                } => remove_temporary_capture(&target.temp_path),
                WorkerResult::ClipboardValidated { path, .. } => remove_temporary_capture(&path),
                _ => {}
            }
        }
    }
}
