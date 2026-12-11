//! Off-thread `yt-dlp` resolution for [`crate::Session`] and for a shell that
//! plays through its own engine (Linux GTK, #993).
//!
//! Portable URL validation, discovery, format selection, JSON parsing, and
//! error classification live in [`okp_core::url_resolver`]. This module owns
//! the background worker, monotonic generation guard (so a late completion can
//! never replace a newer source), and process-group cancellation on replacement,
//! close, or session teardown.
//!
//! A shell with its own engine keeps one [`SessionUrlResolver`] and asks it what
//! Open URL shows ([`SessionUrlResolver::open_url_state`]) and what a submitted
//! text does ([`SessionUrlResolver::plan_open_url`]).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use okp_mpv::{Mpv, MpvError};

use okp_core::url_resolver::{
    self, DEFAULT_RESOLVE_TIMEOUT_MS, OpenUrlPlan, OpenUrlStateView, ResolveControl,
    ResolvedUrlStream, UrlResolveError, UrlResolverConfig, UrlResolverMode,
};

pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// Load the resolved streams and their per-file metadata in libmpv.
pub fn load_resolved_mpv(
    mpv: &Mpv,
    resolved: &ResolvedUrlStream,
    resume_from: Option<f64>,
) -> Result<Option<i64>, MpvError> {
    let mut options = vec![("ytdl", "no".to_owned())];
    if let Some(seconds) = resume_from {
        options.push((
            "start",
            crate::protocol::media_position(seconds).to_string(),
        ));
    }
    for (name, value) in [
        ("force-media-title", &resolved.title),
        ("audio-file", &resolved.audio_url),
        ("user-agent", &resolved.user_agent),
        ("referrer", &resolved.referrer),
    ] {
        if let Some(value) = value {
            options.push((name, value.clone()));
        }
    }
    if let Some(chapters) = resolved.chapters_ffmetadata() {
        options.push(("chapters-file", format!("memory://{chapters}")));
    }
    mpv.set_media_source(None);
    mpv.load_with_file_options(&resolved.media_url, &options)
}

/// Terminal result of one background `yt-dlp` resolution.
pub struct ResolveCompletion {
    pub generation: u64,
    pub original_url: String,
    pub resume_from: Option<f64>,
    pub request_id: u64,
    pub outcome: Result<ResolvedUrlStream, UrlResolveError>,
}

struct ActiveResolution {
    generation: u64,
    control: Arc<ResolveControl>,
}

/// Manages `yt-dlp` configuration and at most one in-flight resolution job.
pub struct SessionUrlResolver {
    config: UrlResolverConfig,
    mpv_options: Vec<(String, String)>,
    generation: u64,
    active: Option<ActiveResolution>,
    inbox: Arc<Mutex<Option<ResolveCompletion>>>,
    notify: Notify,
}

impl SessionUrlResolver {
    pub fn new(notify: Notify, mpv_options: Vec<(String, String)>) -> Self {
        Self {
            config: UrlResolverConfig::default(),
            mpv_options,
            generation: 0,
            active: None,
            inbox: Arc::new(Mutex::new(None)),
            notify,
        }
    }

    /// Update the resolver mode, executable override, and/or bounded timeout.
    pub fn configure(
        &mut self,
        mode: UrlResolverMode,
        executable: Option<String>,
        timeout_ms: Option<u64>,
    ) -> Result<(), String> {
        let timeout_ms = match timeout_ms {
            Some(0) => return Err("url resolver timeout_ms must be greater than zero".to_owned()),
            Some(ms) => ms,
            None => self.config.timeout_ms.max(1),
        };
        let executable = executable
            .map(|path| path.trim().to_owned())
            .filter(|path| !path.is_empty())
            .map(PathBuf::from);
        if mode == UrlResolverMode::Executable && executable.is_none() {
            return Err("executable mode requires a non-empty executable path".to_owned());
        }
        self.config = UrlResolverConfig {
            mode,
            executable: if mode == UrlResolverMode::Executable {
                executable
            } else {
                None
            },
            timeout_ms: timeout_ms.min(DEFAULT_RESOLVE_TIMEOUT_MS * 4),
        };
        Ok(())
    }

    /// Supply the shell's current raw mpv options before starting a resolve.
    pub fn set_mpv_options(&mut self, options: Vec<(String, String)>) {
        self.mpv_options = options;
    }

    /// Discover `yt-dlp` using the current configuration.
    #[must_use]
    pub fn discover(&self) -> Option<PathBuf> {
        url_resolver::discover_yt_dlp(&self.config)
    }

    /// Current Open URL presentation state (tooling hint and availability).
    #[must_use]
    pub fn open_url_state(&self) -> OpenUrlStateView {
        OpenUrlStateView::new(self.discover().is_some())
    }

    /// Validate and plan an Open URL / paste / drop string without touching playback.
    #[must_use]
    pub fn plan_open_url(&self, text: &str) -> OpenUrlPlan {
        url_resolver::plan_open_url(text, self.discover().is_some())
    }

    /// Format selector chosen for `original_url` given this session's mpv options.
    #[must_use]
    pub fn select_format_for(&self, original_url: &str) -> String {
        url_resolver::select_ytdl_format(
            original_url,
            self.mpv_options
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        )
    }

    /// Format selector a replay of `url` is saved with: the one playback resolves a
    /// `yt-dlp` page with, otherwise the user's own `ytdl-format` option, if any.
    #[must_use]
    pub fn replay_format_for(&self, url: &str) -> Option<String> {
        if url_resolver::needs_yt_dlp(url) {
            return Some(self.select_format_for(url));
        }
        okp_core::network_media::url_load_options(
            url,
            self.mpv_options
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        )
        .ytdl_format()
        .map(str::to_owned)
    }

    /// True while an off-thread `yt-dlp` job for the current source is still running.
    #[must_use]
    pub fn is_resolving(&self) -> bool {
        self.active.is_some()
    }

    /// Start resolving `original_url` on a dedicated worker thread. Cancels any
    /// previous in-flight resolution first.
    pub fn start(
        &mut self,
        executable: PathBuf,
        original_url: String,
        resume_from: Option<f64>,
        request_id: u64,
    ) {
        self.cancel();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let control = Arc::new(ResolveControl::new());
        let format = url_resolver::select_ytdl_format(
            &original_url,
            self.mpv_options
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        );
        let timeout = Duration::from_millis(self.config.timeout_ms.max(1));
        let worker_control = Arc::clone(&control);
        let inbox = Arc::clone(&self.inbox);
        let notify = Arc::clone(&self.notify);
        let worker_url = original_url.clone();

        self.active = Some(ActiveResolution {
            generation,
            control,
        });

        let spawned = thread::Builder::new()
            .name(format!("okp-url-resolve-{generation}"))
            .spawn(move || {
                let outcome = url_resolver::resolve_with_yt_dlp(
                    &executable,
                    &worker_url,
                    &format,
                    timeout,
                    &worker_control,
                );
                let mut slot = inbox
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                // A cancelled worker must never overwrite the next worker's completion.
                if worker_control.is_cancelled() {
                    return;
                }
                *slot = Some(ResolveCompletion {
                    generation,
                    original_url: worker_url,
                    resume_from,
                    request_id,
                    outcome,
                });
                drop(slot);
                notify();
            });

        if let Err(error) = spawned {
            let mut slot = self
                .inbox
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *slot = Some(ResolveCompletion {
                generation,
                original_url,
                resume_from,
                request_id,
                outcome: Err(UrlResolveError::Failed {
                    detail: format!("Could not start yt-dlp worker: {error}"),
                }),
            });
            drop(slot);
            (self.notify)();
        }
    }

    /// Cancel any in-flight resolution and invalidate late completions.
    pub fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(active) = self.active.take() {
            active.control.cancel();
        }
        let mut slot = self
            .inbox
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.take();
    }

    /// Collect the completed resolution if it still belongs to the active generation.
    pub fn poll(&mut self) -> Option<ResolveCompletion> {
        let completion = {
            let mut slot = self
                .inbox
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            slot.take()
        }?;
        if completion.generation != self.generation {
            return None;
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.generation == completion.generation)
        {
            self.active = None;
        }
        Some(completion)
    }
}

impl Drop for SessionUrlResolver {
    fn drop(&mut self) {
        self.cancel();
    }
}
