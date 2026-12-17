//! The engine seam: what the session needs from libmpv, and the libmpv adapter.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use okp_core::playlist::PlaylistItem;
use okp_core::settings_store::{AudioSettingsEdit, PictureAdjustment};
use okp_core::url_resolver::{ResolvedChapter, ResolvedUrlStream};
use okp_core::video_geometry::VideoGeometry;
use okp_mpv::{
    AbLoopState, Chapter, EntryEvent, Mpv, OpenGlRenderer, PlaybackState, RenderUpdate, Track,
    VideoDimensions,
};

use crate::presentation::{LogContext, PresentationMeter};
use crate::protocol::{
    Command, EngineDiagnostics, MediaSource, RenderApi, SeekMode, SeekPrecision, SessionConfig,
    TrackKind, media_position, seek_seconds,
};

/// Called by the engine, on an engine thread, whenever its observed state or
/// lifecycle queue may have changed.
pub(crate) type ChangeListener = Arc<dyn Fn() + Send + Sync>;

/// What the engine currently reports. Plain data, read without blocking.
#[derive(Debug, Clone, Default)]
pub(crate) struct Observation {
    pub(crate) playback: PlaybackState,
    pub(crate) subtitle_delay: f64,
    /// `sub-scale`, which holds across files; `None` before the engine reports it.
    pub(crate) subtitle_scale: Option<f64>,
    /// Active secondary subtitle track id (`secondary-sid`), if any.
    pub(crate) secondary_subtitle_id: Option<i64>,
    pub(crate) buffering: bool,
    /// Playback can be pending without a cache pause during a demuxer seek.
    pub(crate) waiting_for_playback: bool,
    /// How far the cache has refilled towards resuming, in percent, when the
    /// engine reports it.
    pub(crate) buffering_percent: Option<i64>,
    pub(crate) tracks: Vec<Track>,
    pub(crate) chapters: Vec<Chapter>,
    pub(crate) title: Option<String>,
    pub(crate) video: Option<VideoDimensions>,
    pub(crate) video_decoder: Option<String>,
    pub(crate) video_transfer: Option<String>,
    pub(crate) audio_metadata: Option<okp_mpv::AudioMetadata>,
    pub(crate) audio_output: okp_mpv::AudioOutput,
    pub(crate) audio_delay: f64,
    pub(crate) ab_loop: AbLoopState,
}

pub(crate) trait Engine: Send + Sync {
    /// Carry out a command the core state machine has already accepted. For an
    /// open, returns the engine's id for the new load when it reports one; the
    /// load's events carry the same id.
    ///
    /// An open's track choices are not applied here: the session selects them
    /// once the file has loaded and shows it has those tracks.
    fn forward(&self, command: &Command, request_id: u64) -> Result<Option<i64>, String>;

    /// A restore must be silent from the first sample. Never fall back to an
    /// ordinary load followed by a separately queued pause or seek.
    fn open_paused(&self, _source: &MediaSource, _seconds: f64) -> Result<Option<i64>, String> {
        Err("Paused loading is unavailable.".to_owned())
    }

    /// Load a resolved stream produced by `yt-dlp`, keeping file-local title,
    /// separate audio track, and HTTP headers isolated to this entry. Return
    /// the exact engine path too, for end events without a playlist entry id.
    fn forward_resolved_url(
        &self,
        resolved: &ResolvedUrlStream,
        resume_from: Option<f64>,
        _private: bool,
    ) -> Result<(Option<i64>, String), String> {
        self.forward(
            &Command::Open {
                source: MediaSource {
                    kind: crate::protocol::SourceKind::Url,
                    location: resolved.media_url.clone(),
                    path_bytes: None,
                },
                resume_from,
                audio_track: None,
                subtitle_track: None,
            },
            0,
        )
        .map(|entry| (entry, resolved.media_url.clone()))
    }

    /// Variant of [`Engine::forward_resolved_url`] handing off validated one-shot
    /// open HTTP responses captured during public VOD pre-open checks.
    fn forward_resolved_url_with_probe(
        &self,
        resolved: &ResolvedUrlStream,
        resume_from: Option<f64>,
        private: bool,
        probed: Option<okp_core::youtube_stream::ProbedVodTracks>,
    ) -> Result<(Option<i64>, String), String> {
        self.start_resolved_url(resolved, resume_from, private, probed, false)
            .map(|(entry, target, _)| (entry, target))
    }

    /// Return whether this load is held silently for a transport check.
    fn start_resolved_url(
        &self,
        resolved: &ResolvedUrlStream,
        resume_from: Option<f64>,
        private: bool,
        _probed: Option<okp_core::youtube_stream::ProbedVodTracks>,
        _check_guest: bool,
    ) -> Result<(Option<i64>, String, bool), String> {
        self.forward_resolved_url(resolved, resume_from, private)
            .map(|(entry, target)| (entry, target, false))
    }

    fn youtube_handoff_refusal(&self) -> Option<u16> {
        None
    }

    fn release_guest_start(&self) -> Result<(), String> {
        self.forward(&Command::SetPaused { paused: false }, 0)
            .map(|_| ())
    }

    /// Stop any previously loaded engine media while `yt-dlp` resolves a new URL.
    fn stop_for_resolution(&self) {}

    fn apply_resolved_chapters(&self, _chapters: &[ResolvedChapter]) {}

    /// Load a local replay-cache file on behalf of an original online URL while
    /// the session preserves the canonical URL as the logical source.
    fn forward_cached_replay(
        &self,
        local_path: &std::path::Path,
        resume_from: Option<f64>,
    ) -> Result<Option<i64>, String> {
        self.forward(
            &Command::Open {
                source: MediaSource::local(local_path),
                resume_from,
                audio_track: None,
                subtitle_track: None,
            },
            0,
        )
    }

    /// Add `path` as an external audio track of the current file, titled `title`; select it
    /// when `select`, otherwise leave the current selection alone.
    fn add_external_audio(&self, _path: &str, _title: &str, _select: bool) -> Result<(), String> {
        Err("external audio tracks are not supported by this engine".to_owned())
    }

    fn select_jellyfin_audio(
        &self,
        _track: &okp_core::jellyfin::AudioChoice,
        _request_id: u64,
    ) -> Result<(), String> {
        Err("External Jellyfin audio is unavailable.".to_owned())
    }

    /// Route the current file's audio through an mpv `lavfi-complex` graph for this file only
    /// (`file-local-options`, so the next file starts with the engine's own track choice).
    fn set_audio_graph(&self, _graph: &str) -> Result<(), String> {
        Err("audio filter graphs are not supported by this engine".to_owned())
    }

    fn frame_step(&self, _forward: bool, _request_id: u64) -> Result<(), String> {
        Err("frame stepping is unavailable on this engine".to_owned())
    }

    /// Cycle A–B loop (`ab-loop`) and return the resulting endpoints.
    fn toggle_ab_loop(&self) -> Result<AbLoopState, String> {
        Err("A-B loop is unavailable on this engine".to_owned())
    }

    fn set_ab_loop(&self, _start: f64, _end: f64) -> Result<(), String> {
        Err("A-B loop is unavailable on this engine".to_owned())
    }

    /// Clear both A–B loop endpoints and return the cleared state.
    fn clear_ab_loop(&self) -> Result<AbLoopState, String> {
        Err("A-B loop is unavailable on this engine".to_owned())
    }

    /// Capture the current video frame (clean or with subtitles) as raw pixels asynchronously.
    fn screenshot_raw(&self, _include_subtitles: bool, _request_id: u64) -> Result<(), String> {
        Err("screenshots are unavailable on this engine".to_owned())
    }

    fn preload_jellyfin_subtitle(&self, _path: &str, _language: &str) -> Result<(), String> {
        Err("Subtitle preloading is unavailable.".to_owned())
    }

    /// Select or turn off the secondary subtitle track (`secondary-sid`).
    fn select_secondary_subtitle(&self, _id: Option<i64>) -> Result<(), String> {
        Ok(())
    }

    /// Apply curated subtitle appearance preset options live.
    fn set_subtitle_style(&self, _options: &[(&str, &str)]) -> Result<(), String> {
        Ok(())
    }

    /// Update the configured subtitle baseline vertical position (`sub-pos`, 0..=100)
    /// and re-apply any active OSC lift on top of it.
    fn set_subtitle_position(&self, _position: f64) -> Result<(), String> {
        Ok(())
    }

    /// Update the preferred subtitle language list (`slang`) used on subsequent opens.
    fn set_subtitle_language_preference(&self, _languages: &str) -> Result<(), String> {
        Ok(())
    }

    /// Enable or disable automatic loading of external sidecar subtitle files on subsequent opens.
    fn set_external_subtitle_autoload(&self, _enabled: bool) -> Result<(), String> {
        Ok(())
    }

    /// Step to the previous (`step < 0`) or next (`step > 0`) subtitle cue via libmpv `sub-seek`.
    fn seek_subtitle_cue(&self, _step: i32, _request_id: u64) -> Result<(), String> {
        Ok(())
    }

    fn deband_option(&self) -> Option<String> {
        None
    }

    fn set_deband_option(&self, _value: &str) -> Result<(), String> {
        Err("Live debanding is unavailable on this engine.".to_owned())
    }

    fn set_hardware_decoder(&self, _value: &str) -> Result<(), String> {
        Err("hardware decode settings are unavailable on this engine".to_owned())
    }

    fn set_picture_adjustment(
        &self,
        _adjustment: PictureAdjustment,
        _value: f64,
    ) -> Result<(), String> {
        Err("picture adjustments are unavailable on this engine".to_owned())
    }

    fn set_video_geometry(&self, _geometry: VideoGeometry) -> Result<(), String> {
        Err("video geometry is unavailable on this engine".to_owned())
    }

    fn observe(&self) -> Observation;

    fn inspect_media_info(&self) -> Option<(i64, okp_mpv::MediaInfo)> {
        None
    }

    fn apply_audio_setting(&self, _edit: &AudioSettingsEdit) -> Result<(), String> {
        Err("Audio settings are unavailable on this engine.".to_owned())
    }
    fn normalization_requires_tags(&self) -> bool {
        false
    }
    /// Lifecycle events since the previous call, oldest first.
    fn take_events(&self) -> Vec<EntryEvent>;
    fn set_listener(&self, listener: Option<ChangeListener>);

    fn diagnostics(&self) -> EngineDiagnostics {
        EngineDiagnostics::default()
    }

    /// Keep captions above the controls that overlap the bottom of the video surface.
    fn set_subtitle_clearance(&self, _surface_height: f64, _obscured_bottom: f64) -> bool {
        false
    }

    /// Reserve space for title chrome above a secondary text subtitle.
    fn set_secondary_subtitle_clearance(&self, _reference_height: f64, _obscured_top: f64) -> bool {
        false
    }

    /// Create the OpenGL render context with advanced control and `on_update`
    /// installed; the caller's OpenGL context is current.
    fn render_create(&self, _on_update: RenderUpdate) -> Result<(), String> {
        Err(NO_RENDERING.to_owned())
    }
    /// Serve the render thread's share of the engine's work after `on_update`
    /// fired; true when a new frame is due.
    fn render_update(&self) -> bool {
        false
    }
    /// Draw the due (or current) frame into the bound framebuffer.
    fn render(&self, _width: i32, _height: i32) -> Result<(), String> {
        Err(NO_RENDERING.to_owned())
    }
    /// The frame drawn last has been presented. Returns the swaps reported to
    /// the render context so far, 0 without one.
    fn render_report_swap(&self) -> u64 {
        0
    }
    /// Free the render context, if there is one.
    fn render_destroy(&self) {}
}

const NO_RENDERING: &str = "this engine does not render";

/// libmpv through `okp-mpv`.
pub(crate) struct MpvEngine {
    /// The render context, behind its own lock so render calls never overlap.
    /// Declared before `mpv` so it is dropped first, as libmpv requires.
    renderer: Mutex<Option<OpenGlRenderer>>,
    mpv: Mpv,
    jellyfin_options: Vec<(&'static str, String)>,
    youtube_options: Vec<(&'static str, String)>,
    youtube_stream_options: Vec<(&'static str, String)>,
    mpv_version: Option<String>,
    ffmpeg_version: Option<String>,
    normalization_requires_tags: bool,
    base_subtitle_position: Mutex<f64>,
    last_clearance: Mutex<Option<(f64, f64)>>,
    base_subtitle_margin: i64,
    subtitle_margin: Mutex<i64>,
    /// New video frames that reached the screen, from the render context's
    /// count after each swap. Separate from `renderer` so a query never waits
    /// for a draw.
    presentation: Mutex<PresentationMeter>,
    cache_scope: String,
    active_youtube_uris: Mutex<Vec<String>>,
}

impl Drop for MpvEngine {
    fn drop(&mut self) {
        self.cancel_active_youtube_streams(false);
    }
}

// SAFETY: the libmpv client API is thread-safe, and `Mpv` serialises its own
// shared state (the event pump publishes behind mutexes). Across threads the
// session uses only `&self` methods: commands and `observed_*` reads, which
// libmpv allows from any thread, and the render context, which lives in
// `renderer` behind its own mutex so its calls never overlap and which libmpv
// lets run alongside client API calls. The `&mut Mpv` render methods are not
// reachable through this adapter. The render context is freed before the handle,
// and the handle is destroyed by `Drop` once no thread can use it.
unsafe impl Send for MpvEngine {}
unsafe impl Sync for MpvEngine {}

impl MpvEngine {
    pub(crate) fn new(
        config: &SessionConfig,
        hwdec: &str,
        startup_options: &[(String, String)],
    ) -> Result<Self, String> {
        let mut options = engine_options(config);
        options.extend_from_slice(startup_options);
        let mut mpv = Mpv::new_with_options(hwdec, &options)
            .map_err(|error| format!("libmpv could not start: {error}"))?;
        let (mpv_version, ffmpeg_version) = mpv.runtime_versions();
        #[cfg(target_os = "macos")]
        let normalization_requires_tags = !mpv.supports_dynamic_audio_normalization();
        #[cfg(not(target_os = "macos"))]
        let normalization_requires_tags = false;
        let base_subtitle_position = mpv.subtitle_position().ok().flatten().unwrap_or(100.0);
        let base_subtitle_margin = mpv.subtitle_margin_y().ok().flatten().unwrap_or(22);
        // CoreAudio supplies the inventory to the macOS shell. Headless
        // sessions skip desktop device discovery.
        if cfg!(target_os = "macos") && config.app.platform == okp_core::app::Platform::MacOs {
            mpv.start_event_pump();
        } else {
            mpv.start_event_pump_without_audio_devices();
        }
        let cache_scope_seed = format!(
            "{}\0{}",
            config.data_dir.to_string_lossy(),
            config.cache_dir.to_string_lossy()
        );
        Ok(Self {
            renderer: Mutex::new(None),
            jellyfin_options: jellyfin_cache_options(&options),
            youtube_options: youtube_cache_options(&options),
            youtube_stream_options: youtube_stream_options(&options),
            mpv,
            mpv_version,
            ffmpeg_version,
            normalization_requires_tags,
            base_subtitle_position: Mutex::new(base_subtitle_position),
            last_clearance: Mutex::new(None),
            base_subtitle_margin,
            subtitle_margin: Mutex::new(base_subtitle_margin),
            presentation: Mutex::new(PresentationMeter::from_env(Instant::now())),
            cache_scope: okp_core::sha256sums::sha256_hex(cache_scope_seed.as_bytes()),
            active_youtube_uris: Mutex::new(Vec::new()),
        })
    }

    fn apply_effective_subtitle_position(&self) -> Result<(), String> {
        use okp_core::subtitle_lift;

        let base = *self
            .base_subtitle_position
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let clearance = *self
            .last_clearance
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let position = match clearance {
            Some((surface_height, obscured_bottom)) => {
                let lift = subtitle_lift::for_surface(surface_height, obscured_bottom, 0.0);
                if lift == 0.0 {
                    base
                } else {
                    // mpv 0.36 accepts only integer sub-pos values. Round towards more clearance.
                    subtitle_lift::apply_to_position(base, lift).floor()
                }
            }
            None => base,
        };
        self.mpv
            .set_subtitle_position_async(position)
            .map_err(|error| error.to_string())
    }

    fn open(
        &self,
        source: &MediaSource,
        resume_from: Option<f64>,
        paused: bool,
    ) -> Result<Option<i64>, String> {
        // The start position is file-local, so libmpv applies it as this file
        // loads, not to whatever is loaded when a later seek would arrive.
        let mut options: Vec<(&str, String)> = resume_from
            .map(|seconds| ("start", media_position(seconds).to_string()))
            .into_iter()
            .collect();
        if paused {
            options.push(("pause", "yes".to_owned()));
        }
        let target = match source.to_item() {
            PlaylistItem::Local(path) => {
                self.mpv.set_media_source(Some(path.clone()));
                path.to_string_lossy().into_owned()
            }
            PlaylistItem::Url(url) => {
                self.mpv.set_media_source(None);
                if okp_core::jellyfin::is_direct_play(&url) {
                    // A missing edition has no trusted title until the stream
                    // callback rechecks it. Only a live retry ticket may reach
                    // that callback without a title.
                    if let Some(title) = okp_core::jellyfin::direct_play_title(&url) {
                        options.push(("force-media-title", title));
                    } else if !okp_core::jellyfin::is_unavailable_playlist_stream(&url) {
                        return Err("Open this video again from the Jellyfin library.".into());
                    }
                    options.extend_from_slice(&self.jellyfin_options);
                    options.extend(okp_core::jellyfin::initial_tracks(&url));
                }
                url
            }
        };
        self.cancel_active_youtube_streams(true);
        self.mpv
            .load_with_file_options(&target, &options)
            .map_err(|error| error.to_string())
    }

    fn current_playback_fraction(&self) -> Option<f64> {
        let playback = self.mpv.observed_playback_state();
        let pos = playback.time_pos?;
        let dur = playback.duration?;
        (pos.is_finite() && dur.is_finite() && dur > 0.0 && pos > 0.5)
            .then(|| (pos / dur).clamp(0.0, 0.995))
    }

    fn cancel_active_youtube_streams(&self, save_position: bool) {
        let uris = {
            let mut guard = self
                .active_youtube_uris
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        if !uris.is_empty() {
            if save_position {
                okp_core::youtube_stream::cancel_handoffs_with_position(
                    &uris,
                    self.current_playback_fraction(),
                );
            } else {
                okp_core::youtube_stream::cancel_handoffs(&uris);
            }
        }
    }

    fn replace_active_youtube_streams(&self, uris: Vec<String>) {
        let previous = {
            let mut guard = self
                .active_youtube_uris
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::replace(&mut *guard, uris)
        };
        if !previous.is_empty() {
            okp_core::youtube_stream::cancel_handoffs(&previous);
        }
    }

    fn presentation(&self) -> std::sync::MutexGuard<'_, PresentationMeter> {
        self.presentation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn renderer(&self) -> std::sync::MutexGuard<'_, Option<OpenGlRenderer>> {
        self.renderer.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// libmpv's custom stream callback does not identify the source as a network
/// stream. Keep a seekable packet cache for arrows in both directions, scoped
/// to this load. No disk spool or initial wait to fill the buffer.
fn jellyfin_cache_options(startup: &[(String, String)]) -> Vec<(&'static str, String)> {
    [
        ("cache", "yes"),
        ("cache-secs", "20"),
        ("demuxer-max-bytes", "134217728"),     // 128 MiB ahead
        ("demuxer-max-back-bytes", "67108864"), // 64 MiB behind
        ("cache-pause-initial", "no"),
        ("cache-on-disk", "no"),
    ]
    .into_iter()
    .filter(|(name, _)| *name == "cache-on-disk" || !startup.iter().any(|(key, _)| key == name))
    .map(|(name, value)| (name, value.to_owned()))
    .collect()
}

/// Let mpv buffer before the clock begins and when it restarts after a
/// seek. The threshold is media time, so a warm seek incurs no fixed wait.
/// Keep the demuxer's read-ahead and back buffer, including user limits.
pub(crate) fn youtube_cache_options(startup: &[(String, String)]) -> Vec<(&'static str, String)> {
    let configured = |name: &str| {
        startup
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    if configured("cache") == Some("no") {
        return Vec::new();
    }
    let mut options = Vec::new();
    if configured("cache").is_none() {
        options.push(("cache", "yes".to_owned()));
    }
    if configured("cache-pause") != Some("no") {
        if configured("cache-pause-initial").is_none() {
            options.push(("cache-pause-initial", "yes".to_owned()));
        }
        if configured("cache-pause-wait").is_none() {
            options.push(("cache-pause-wait", "1".to_owned()));
        }
    }
    options
}

pub(crate) fn youtube_stream_options(startup: &[(String, String)]) -> Vec<(&'static str, String)> {
    [
        ("demuxer-max-bytes", "134217728"),     // 128 MiB ahead
        ("demuxer-max-back-bytes", "67108864"), // 64 MiB behind
        ("cache-on-disk", "no"),
    ]
    .into_iter()
    .filter(|(name, _)| *name == "cache-on-disk" || !startup.iter().any(|(key, _)| key == name))
    .map(|(name, value)| (name, value.to_owned()))
    .collect()
}

fn is_okpyt_allowed_url(url: &str) -> bool {
    okp_core::youtube_stream::is_eligible_stream_url(url)
        || (cfg!(test) && okp_core::youtube_stream::is_test_loopback_stream_url(url))
}

#[allow(clippy::too_many_arguments)]
fn resolved_engine_target(
    resolved: &ResolvedUrlStream,
    youtube_options: &[(&'static str, String)],
    youtube_stream_options: &[(&'static str, String)],
    options: &mut Vec<(&'static str, String)>,
    resume_from: Option<f64>,
    cache_scope: Option<&str>,
    mpv_version: Option<&str>,
    probed: Option<okp_core::youtube_stream::ProbedVodTracks>,
) -> (String, Vec<String>) {
    let eligible_video = resolved.is_youtube_vod() && is_okpyt_allowed_url(&resolved.media_url);
    let eligible_audio = resolved
        .audio_url
        .as_deref()
        .is_none_or(is_okpyt_allowed_url);
    if eligible_video && eligible_audio {
        options.extend_from_slice(youtube_options);
        options.extend_from_slice(youtube_stream_options);
        let private = cache_scope.is_none();
        let (probed_video, probed_audio) = if !private {
            probed.map_or((None, None), |tracks| (tracks.video, tracks.audio))
        } else {
            (None, None)
        };
        let spec_cache_scope = cache_scope.map(str::to_owned);
        let resume_fraction = cache_scope
            .and(resume_from)
            .zip(resolved.duration)
            .and_then(|(pos, dur)| {
                (pos.is_finite() && dur.is_finite() && dur > 0.0 && pos > 0.5)
                    .then(|| (pos / dur).clamp(0.0, 0.995))
            });
        let video_uri = okp_core::youtube_stream::register_handoff_with_probe(
            okp_core::youtube_stream::StreamSpec {
                url: resolved.media_url.clone(),
                user_agent: resolved.user_agent.clone(),
                referrer: resolved.referrer.clone(),
                content_length: resolved.media_content_length,
                is_audio: false,
                private,
                ext_hint: resolved.media_ext.clone(),
                cache_scope: spec_cache_scope.clone(),
                resume_fraction,
                allow_test_loopback: cfg!(test),
            },
            probed_video,
        );
        if let Some(audio) = &resolved.audio_url {
            if resolved.title.is_none() {
                options.push(("force-media-title", "YouTube".to_owned()));
            }
            // Only the generated EDL on runtimes that restrict callbacks needs
            // this per-file override. Keep nested lavf protocols disabled.
            if okp_mpv::edl_restricts_callbacks(mpv_version) {
                options.push(("load-unsafe-playlists", "yes".to_owned()));
            }
            options.push(("demuxer-lavf-o", "protocol_whitelist=okp_none".to_owned()));
            let audio_uri = okp_core::youtube_stream::register_handoff_with_probe(
                okp_core::youtube_stream::StreamSpec {
                    url: audio.clone(),
                    user_agent: resolved.user_agent.clone(),
                    referrer: resolved.referrer.clone(),
                    content_length: resolved.audio_content_length,
                    is_audio: true,
                    private,
                    ext_hint: resolved.audio_ext.clone(),
                    cache_scope: spec_cache_scope,
                    resume_fraction,
                    allow_test_loopback: cfg!(test),
                },
                probed_audio,
            );
            let target = format!(
                "edl://!no_clip;!no_chapters;%{}%{video_uri};!new_stream;!no_clip;!no_chapters;%{}%{audio_uri}",
                video_uri.len(),
                audio_uri.len()
            );
            return (target, vec![video_uri, audio_uri]);
        }
        if resolved.title.is_none() {
            options.push(("force-media-title", "YouTube".to_owned()));
        }
        return (video_uri.clone(), vec![video_uri]);
    }
    if resolved.is_youtube_vod() {
        options.extend_from_slice(youtube_stream_options);
    }
    (
        resolved_target(resolved, youtube_options, options),
        Vec::new(),
    )
}

fn resolved_target(
    resolved: &ResolvedUrlStream,
    youtube_options: &[(&'static str, String)],
    options: &mut Vec<(&'static str, String)>,
) -> String {
    if resolved.is_youtube_vod() {
        options.extend_from_slice(youtube_options);
        if let Some(audio) = &resolved.audio_url {
            // Never let mpv use the EDL with both signed URLs as a title.
            if resolved.title.is_none() {
                options.push(("force-media-title", "YouTube".to_owned()));
            }
            // mpv bases cache pauses on the main demuxer. With audio-file
            // the video cache can be full while the separate audio stalls.
            // Parallel EDL streams share one timeline demuxer. Byte-length
            // quoting keeps URL punctuation out of the EDL grammar.
            let video = &resolved.media_url;
            return format!(
                "edl://!no_clip;!no_chapters;%{}%{video};!new_stream;!no_clip;!no_chapters;%{}%{audio}",
                video.len(),
                audio.len()
            );
        }
    } else if let Some(audio) = &resolved.audio_url {
        options.push(("audio-file", audio.clone()));
    }
    resolved.media_url.clone()
}

pub(crate) struct ResolvedLoad {
    pub(crate) target: String,
    pub(crate) uris: Vec<String>,
    pub(crate) held: bool,
    pub(crate) options: Vec<(&'static str, String)>,
}

/// One transport and file-local option set for Session and shells which
/// own their libmpv instance. No synchronous property reads on the UI thread.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_resolved_load(
    mpv: &Mpv,
    resolved: &ResolvedUrlStream,
    resume_from: Option<f64>,
    cache_scope: Option<&str>,
    mpv_version: Option<&str>,
    probed: Option<okp_core::youtube_stream::ProbedVodTracks>,
    check_guest: bool,
    youtube_options: &[(&'static str, String)],
    youtube_stream_options: &[(&'static str, String)],
) -> ResolvedLoad {
    let mut options: Vec<(&str, String)> = Vec::new();
    let (target, registered_uris) = resolved_engine_target(
        resolved,
        youtube_options,
        youtube_stream_options,
        &mut options,
        resume_from,
        cache_scope,
        mpv_version,
        probed,
    );
    // Pause is an entry option. Queueing it after loadfile can already
    // have sent samples from a refused guest stream to the audio output.
    let held = check_guest
        && cache_scope.is_some()
        && !registered_uris.is_empty()
        && !mpv.observed_playback_state().paused;
    if held {
        options.push(("pause", "yes".to_owned()));
    }
    if let Some(seconds) = resume_from {
        options.push(("start", media_position(seconds).to_string()));
    }
    if let Some(title) = resolved.title.as_ref() {
        options.push(("force-media-title", title.clone()));
    }
    if let Some(user_agent) = resolved.user_agent.as_ref() {
        options.push(("user-agent", user_agent.clone()));
    }
    if let Some(referrer) = resolved.referrer.as_ref() {
        options.push(("referrer", referrer.clone()));
    }
    // The stream URL has no chapters of its own: hand libmpv the page's.
    if let Some(chapters) = resolved.chapters_ffmetadata() {
        options.push(("chapters-file", format!("memory://{chapters}")));
    }
    ResolvedLoad {
        target,
        uris: registered_uris,
        held,
        options,
    }
}

/// Session defaults followed by the shell's options, which win on conflict.
fn engine_options(config: &SessionConfig) -> Vec<(String, String)> {
    let mut options = vec![
        #[cfg(target_os = "macos")]
        ("ao".to_owned(), "coreaudio".to_owned()),
        // The shell owns every key and mouse binding.
        ("input-default-bindings".to_owned(), "no".to_owned()),
        ("input-vo-keyboard".to_owned(), "no".to_owned()),
        // Track and sync choices belong to one file. libmpv keeps them
        // as engine options, so without this a track turned off, or a delay set,
        // would carry into the next file (which may then have nothing to play).
        (
            "reset-on-next-file".to_owned(),
            "aid,sid,secondary-sid,sub-delay,audio-delay,ab-loop-a,ab-loop-b".to_owned(),
        ),
        // The pinned macOS runtime has no Lua, so it exposes no osc option.
        #[cfg(not(target_os = "macos"))]
        ("osc".to_owned(), "no".to_owned()),
    ];
    options.extend(
        config
            .mpv_options
            .iter()
            .map(|option| (option.name.clone(), option.value.clone())),
    );
    options
}

impl Engine for MpvEngine {
    fn open_paused(&self, source: &MediaSource, seconds: f64) -> Result<Option<i64>, String> {
        self.open(source, Some(seconds), true)
    }

    fn forward(&self, command: &Command, request_id: u64) -> Result<Option<i64>, String> {
        let engine = &self.mpv;
        let result = match command {
            Command::Open {
                source,
                resume_from,
                ..
            } => return self.open(source, *resume_from, false),
            // `load_with_file_options` runs `loadfile` synchronously, so `Close`
            // must also stop synchronously or a queued async `stop` races an
            // immediate reopen (for example reopening a cached replay after close).
            Command::Close {} => {
                self.cancel_active_youtube_streams(true);
                engine.stop_sync()
            }
            Command::SetPaused { paused } => engine.command_async_with_userdata(
                &["set", "pause", if *paused { "yes" } else { "no" }],
                request_id,
            ),
            Command::TogglePause {} => {
                engine.command_async_with_userdata(&["cycle", "pause"], request_id)
            }
            Command::Seek {
                seconds,
                mode,
                precision,
            } => engine.command_async_with_userdata(
                &[
                    "seek",
                    &seek_seconds(*seconds, *mode).to_string(),
                    seek_flags(*mode, *precision),
                ],
                request_id,
            ),
            Command::SetVolume { volume } => engine.set_volume(*volume),
            Command::SetMute { muted } => engine.command_async_with_userdata(
                &["set", "mute", if *muted { "yes" } else { "no" }],
                request_id,
            ),
            Command::SetSpeed { speed } => engine.set_speed(*speed),
            Command::SelectTrack { kind, id } => match kind {
                TrackKind::Audio => engine.select_audio(*id),
                TrackKind::Subtitle => engine.select_subtitle(*id),
            },
            Command::SetSubtitleDelay { seconds } => engine.set_subtitle_delay(*seconds),
            Command::AudioSettings {
                action: crate::protocol::AudioSettingsAction::SetDelay { seconds },
            } => engine.set_audio_delay(*seconds),
            // `cached` selects an existing same-path external track instead of
            // duplicating an auto-loaded subtitle. New files are loaded and
            // selected; an unreadable file fails through the command's reply.
            Command::AddSubtitle { path } => {
                engine.command_async_with_userdata(&["sub-add", path, "cached"], request_id)
            }
            Command::SetSubtitleScale { scale } => engine.set_subtitle_scale(*scale),
            // The session resolves a size nudge into a `set_subtitle_scale` first.
            Command::NudgeSubtitleScale { .. } => {
                return Err("a subtitle size nudge must be resolved by the session".to_owned());
            }
            Command::Playlist { .. } => {
                return Err("playlist commands are carried out by the session".to_owned());
            }
            // The session carries history actions out itself.
            Command::History { .. } => {
                return Err("a history action is not an engine command".to_owned());
            }
            Command::SetAppearanceTheme { .. } => {
                return Err("an appearance setting is not an engine command".to_owned());
            }
            Command::SetPlaybackSettings { .. } | Command::AudioSettings { .. } => {
                return Err("a playback setting is not an engine command".to_owned());
            }
            Command::Lyrics { .. } => {
                return Err("a lyrics action is not an engine command".to_owned());
            }
            Command::Karaoke { .. } => {
                return Err("a karaoke action is not an engine command".to_owned());
            }
            Command::ConfigureUrlResolver { .. }
            | Command::PrefetchUrl { .. }
            | Command::CancelUrlOpen { .. } => {
                return Err("the session handles URL resolver commands".to_owned());
            }
            Command::RestoreQueue {}
            | Command::DiscardQueueResume {}
            | Command::CloseForQuit {}
            | Command::HandleLink { .. }
            | Command::HandleLaunchArgs { .. }
            | Command::SetUriSchemeHandling { .. }
            | Command::ReplayCache { .. } => {
                return Err("integration handoffs are carried out by the session".to_owned());
            }
            Command::Chapters { .. } => {
                return Err("a chapters action is not an engine command".to_owned());
            }
            Command::SeekDetails { .. } => {
                return Err("a seek details action is not an engine command".to_owned());
            }
            Command::Screenshot { .. } => {
                return Err("a screenshot action is not an engine command".to_owned());
            }
            Command::ClipExport { .. } => {
                return Err("a clip export action is not an engine command".to_owned());
            }
            Command::VideoSettings { .. } | Command::SetMpvConfig { .. } => {
                return Err("a video settings edit is not an engine command".to_owned());
            }
            Command::EditShortcuts { .. } => {
                return Err("a shortcut edit is not an engine command".to_owned());
            }
            Command::Subtitles { .. } => {
                return Err("a subtitles action is not an engine command".to_owned());
            }
            Command::SaveVideo { .. } => {
                return Err("a save video action is not an engine command".to_owned());
            }
            Command::YoutubeAccess { .. } => {
                return Err("a YouTube access action is not an engine command".to_owned());
            }
            // The session resolves an invoked registry command to the command it
            // stands for before anything reaches the engine.
            Command::InvokeCommand { id } => {
                return Err(format!("invoke_command `{id}` is not an engine command"));
            }
            // The session resolves a nudge into a `set_volume` first.
            Command::NudgeVolume { .. } => {
                return Err("a volume nudge must be resolved by the session".to_owned());
            }
            // And a mute toggle into a `set_volume` or a `set_mute`.
            Command::ToggleMute {} => {
                return Err("a mute toggle must be resolved by the session".to_owned());
            }
        };
        result.map(|()| None).map_err(|error| error.to_string())
    }

    fn forward_resolved_url(
        &self,
        resolved: &ResolvedUrlStream,
        resume_from: Option<f64>,
        private: bool,
    ) -> Result<(Option<i64>, String), String> {
        self.forward_resolved_url_with_probe(resolved, resume_from, private, None)
    }

    fn start_resolved_url(
        &self,
        resolved: &ResolvedUrlStream,
        resume_from: Option<f64>,
        private: bool,
        probed: Option<okp_core::youtube_stream::ProbedVodTracks>,
        check_guest: bool,
    ) -> Result<(Option<i64>, String, bool), String> {
        self.cancel_active_youtube_streams(true);
        let ResolvedLoad {
            target,
            uris: registered_uris,
            held,
            options,
        } = prepare_resolved_load(
            &self.mpv,
            resolved,
            resume_from,
            (!private).then_some(self.cache_scope.as_str()),
            self.mpv_version.as_deref(),
            probed,
            check_guest,
            &self.youtube_options,
            &self.youtube_stream_options,
        );
        self.mpv.set_media_source(None);
        if !registered_uris.is_empty() {
            self.replace_active_youtube_streams(registered_uris);
        }
        okp_core::open_trace::mark("mpv loadfile");
        match self.mpv.load_with_file_options(&target, &options) {
            Ok(entry) => Ok((entry, target, held)),
            Err(error) => {
                self.cancel_active_youtube_streams(false);
                Err(error.to_string())
            }
        }
    }

    fn youtube_handoff_refusal(&self) -> Option<u16> {
        let uris = self
            .active_youtube_uris
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if uris.is_empty() {
            return None;
        }
        okp_core::youtube_stream::handoff_refusal(&uris)
    }

    fn release_guest_start(&self) -> Result<(), String> {
        self.mpv
            .set_paused(false)
            .map_err(|error| error.to_string())
    }

    fn stop_for_resolution(&self) {
        self.cancel_active_youtube_streams(true);
        let _ = self.mpv.stop_sync();
    }

    fn apply_resolved_chapters(&self, chapters: &[ResolvedChapter]) {
        let chapters: Vec<_> = chapters
            .iter()
            .map(|chapter| (chapter.start, chapter.title.as_deref()))
            .collect();
        let _ = self.mpv.set_chapters(&chapters);
    }

    fn add_external_audio(&self, path: &str, title: &str, select: bool) -> Result<(), String> {
        let flag = if select { "select" } else { "auto" };
        self.mpv
            .command_async_with_userdata(&["audio-add", path, flag, title], 0)
            .map_err(|error| error.to_string())
    }

    fn select_jellyfin_audio(
        &self,
        track: &okp_core::jellyfin::AudioChoice,
        request_id: u64,
    ) -> Result<(), String> {
        self.mpv
            .command_async_with_userdata(
                &[
                    "audio-add",
                    &track.uri,
                    "cached",
                    &track.title,
                    &track.language,
                ],
                request_id,
            )
            .map_err(|e| e.to_string())
    }

    fn set_audio_graph(&self, graph: &str) -> Result<(), String> {
        self.mpv
            .command_async_with_userdata(&["set", "file-local-options/lavfi-complex", graph], 0)
            .map_err(|error| error.to_string())
    }

    fn frame_step(&self, forward: bool, request_id: u64) -> Result<(), String> {
        let result = if forward {
            self.mpv.frame_step_async_with_userdata(request_id)
        } else {
            self.mpv.frame_back_step_async_with_userdata(request_id)
        };
        result.map_err(|error| error.to_string())
    }

    fn toggle_ab_loop(&self) -> Result<AbLoopState, String> {
        crate::seek_details::toggle_mpv_ab_loop(&self.mpv).map_err(|error| error.to_string())
    }

    fn set_ab_loop(&self, start: f64, end: f64) -> Result<(), String> {
        // The pump may still be delivering the previous clear when the user
        // has just set A. Check mpv itself before changing either endpoint.
        let current = self.mpv.ab_loop_state().map_err(|e| e.to_string())?;
        if current.a.is_some() || current.b.is_some() {
            return Err("Clear the active A–B loop before rehearsing".to_owned());
        }
        self.mpv
            .set_ab_loop(start, end)
            .map_err(|error| error.to_string())
    }

    fn clear_ab_loop(&self) -> Result<AbLoopState, String> {
        self.mpv
            .clear_ab_loop()
            .map_err(|error| error.to_string())?;
        self.mpv.ab_loop_state().map_err(|error| error.to_string())
    }

    fn screenshot_raw(&self, include_subtitles: bool, request_id: u64) -> Result<(), String> {
        self.mpv
            .screenshot_raw_async_with_userdata(include_subtitles, request_id)
            .map_err(|error| error.to_string())
    }

    fn preload_jellyfin_subtitle(&self, path: &str, language: &str) -> Result<(), String> {
        // Unlike an explicit Add Subtitle, this must not turn captions on
        // or replace a subtitle already selected by the viewer.
        self.mpv
            .command_async_with_userdata(&["sub-add", path, "auto", "Jellyfin", language], 0)
            .map_err(|error| error.to_string())
    }

    fn select_secondary_subtitle(&self, id: Option<i64>) -> Result<(), String> {
        self.mpv
            .select_secondary_subtitle(id)
            .map_err(|error| error.to_string())
    }

    fn set_subtitle_style(&self, options: &[(&str, &str)]) -> Result<(), String> {
        self.mpv
            .set_subtitle_style(options)
            .map_err(|error| error.to_string())
    }

    fn set_subtitle_position(&self, position: f64) -> Result<(), String> {
        let clamped = position.clamp(0.0, 100.0);
        *self
            .base_subtitle_position
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = clamped;
        self.apply_effective_subtitle_position()
    }

    fn set_subtitle_language_preference(&self, languages: &str) -> Result<(), String> {
        self.mpv
            .set_subtitle_language_preference(languages)
            .map_err(|error| error.to_string())
    }

    fn set_external_subtitle_autoload(&self, enabled: bool) -> Result<(), String> {
        self.mpv
            .set_external_subtitle_autoload(enabled)
            .map_err(|error| error.to_string())
    }

    fn seek_subtitle_cue(&self, step: i32, request_id: u64) -> Result<(), String> {
        self.mpv
            .seek_subtitle_cue_async_with_userdata(step, request_id)
            .map_err(|error| error.to_string())
    }

    fn deband_option(&self) -> Option<String> {
        self.mpv.deband_option().ok().flatten()
    }

    fn set_deband_option(&self, value: &str) -> Result<(), String> {
        self.mpv
            .set_deband_option(value)
            .map_err(|error| error.to_string())
    }

    fn set_hardware_decoder(&self, value: &str) -> Result<(), String> {
        self.mpv.set_hwdec(value).map_err(|error| error.to_string())
    }

    fn set_picture_adjustment(
        &self,
        adjustment: PictureAdjustment,
        value: f64,
    ) -> Result<(), String> {
        self.mpv
            .set_picture_adjustment(adjustment, value)
            .map_err(|error| error.to_string())
    }

    fn set_video_geometry(&self, geometry: VideoGeometry) -> Result<(), String> {
        self.mpv
            .apply_video_geometry(geometry)
            .map_err(|error| error.to_string())
    }

    fn observe(&self) -> Observation {
        let engine = &self.mpv;
        let diagnostics = engine.observed_playback_diagnostics();
        let (tracks, secondary_subtitle_id) = engine.observed_tracks_and_secondary_subtitle();
        let mut audio_output = engine.observed_audio_output();
        if self.normalization_requires_tags {
            audio_output.normalization = audio_output.replaygain;
        }
        let media = engine.observed_media_info();
        let video_transfer = media
            .as_ref()
            .and_then(|info| {
                info.sections
                    .iter()
                    .find(|section| section.title == "Video")
            })
            .and_then(|section| section.rows.iter().find(|row| row.label == "Transfer"))
            .map(|row| row.value.clone());
        Observation {
            playback: engine.observed_playback_state(),
            subtitle_delay: engine.observed_subtitle_delay(),
            subtitle_scale: Some(engine.observed_subtitle_scale()),
            secondary_subtitle_id,
            buffering: diagnostics.paused_for_cache,
            waiting_for_playback: diagnostics.seeking || diagnostics.core_idle,
            buffering_percent: diagnostics.cache_buffering_state,
            tracks,
            chapters: engine.observed_chapters(),
            title: media.map(|info| info.title),
            video_decoder: diagnostics.hwdec_current,
            video_transfer,
            video: engine.observed_video_dimensions(),
            audio_metadata: engine.observed_audio_metadata(),
            audio_output,
            audio_delay: engine.observed_audio_delay(),
            ab_loop: engine.observed_ab_loop_state(),
        }
    }

    fn inspect_media_info(&self) -> Option<(i64, okp_mpv::MediaInfo)> {
        let (entry, mut info) = self.mpv.inspect_media_info()?;
        // Only a shell that draws through the render context presents frames.
        if self.renderer().is_some() {
            let now = Instant::now();
            let presentation = self.presentation();
            match info
                .sections
                .iter_mut()
                .find(|section| section.title == "Playback")
            {
                Some(section) => presentation.add_rows(section, now),
                None => {
                    let mut section = okp_core::media_info::InfoSection::new("Playback");
                    presentation.add_rows(&mut section, now);
                    info.sections.push(section);
                }
            }
        }
        Some((entry, info))
    }

    fn apply_audio_setting(&self, edit: &AudioSettingsEdit) -> Result<(), String> {
        crate::audio_settings::apply_mpv_setting(&self.mpv, self.normalization_requires_tags, edit)
    }

    fn normalization_requires_tags(&self) -> bool {
        self.normalization_requires_tags
    }

    fn take_events(&self) -> Vec<EntryEvent> {
        self.mpv.take_lifecycle_events_with_entries()
    }

    fn set_listener(&self, listener: Option<ChangeListener>) {
        self.mpv.set_observation_listener(listener);
    }

    fn diagnostics(&self) -> EngineDiagnostics {
        EngineDiagnostics {
            mpv_version: self.mpv_version.clone(),
            ffmpeg_version: self.ffmpeg_version.clone(),
            render_api: self.renderer().as_ref().map(|_| RenderApi::OpenGl),
            hardware_decode: self.mpv.observed_playback_diagnostics().hwdec_current,
        }
    }

    fn set_subtitle_clearance(&self, surface_height: f64, obscured_bottom: f64) -> bool {
        if !surface_height.is_finite() || surface_height <= 0.0 || !obscured_bottom.is_finite() {
            return false;
        }
        *self
            .last_clearance
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((surface_height, obscured_bottom));
        self.apply_effective_subtitle_position().is_ok()
    }

    fn set_secondary_subtitle_clearance(&self, reference_height: f64, obscured_top: f64) -> bool {
        let next = okp_core::subtitle_lift::legacy_secondary_margin(
            self.base_subtitle_margin,
            reference_height,
            obscured_top,
        );
        let mut margin = self
            .subtitle_margin
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if next != *margin {
            if self.mpv.set_subtitle_margin_y_async(next).is_err() {
                return false;
            }
            *margin = next;
        }
        true
    }

    fn render_create(&self, on_update: RenderUpdate) -> Result<(), String> {
        let mut renderer = self.renderer();
        if renderer.is_none() {
            // SAFETY: the renderer lives in `self.renderer`, which is dropped
            // before `self.mpv`.
            let created = unsafe { self.mpv.create_opengl_renderer(on_update) };
            *renderer = Some(created.map_err(|error| error.to_string())?);
        }
        Ok(())
    }

    fn render_update(&self) -> bool {
        self.renderer().as_mut().is_some_and(OpenGlRenderer::update)
    }

    fn render(&self, width: i32, height: i32) -> Result<(), String> {
        match self.renderer().as_mut() {
            Some(renderer) => renderer
                .draw(width, height)
                .map_err(|error| error.to_string()),
            None => Err("the render context has not been created".to_owned()),
        }
    }

    fn render_report_swap(&self) -> u64 {
        let (swaps, presented) = match self.renderer().as_mut() {
            Some(renderer) => (renderer.report_swap(), renderer.presented_frames()),
            None => return 0,
        };
        let now = Instant::now();
        let mut presentation = self.presentation();
        if presentation.sample(presented, now) && presentation.logging() {
            let diagnostics = self.mpv.observed_playback_diagnostics();
            presentation.write_line(
                now,
                LogContext {
                    vo_drops: diagnostics.vo_drops,
                    decoder_drops: diagnostics.decoder_drops,
                    position: self.mpv.observed_playback_state().time_pos,
                },
            );
        }
        swaps
    }

    fn render_destroy(&self) {
        self.renderer().take();
    }
}

fn seek_flags(mode: SeekMode, precision: SeekPrecision) -> &'static str {
    match (mode, precision) {
        (SeekMode::Absolute, SeekPrecision::Exact) => "absolute+exact",
        (SeekMode::Absolute, SeekPrecision::Keyframe) => "absolute+keyframes",
        (SeekMode::Relative, SeekPrecision::Exact) => "relative+exact",
        (SeekMode::Relative, SeekPrecision::Keyframe) => "relative+keyframes",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::MpvOption;
    use okp_core::app::AppIdentity;

    #[test]
    fn only_finite_youtube_pages_get_the_vod_cache_and_parallel_streams() {
        let mut stream = okp_core::url_resolver::parse_yt_dlp_json(
            r#"{"duration":60,"url":"https://cdn.example/movie.mp4"}"#,
            "https://youtu.be/fixture0001",
        )
        .unwrap();
        let cache = youtube_cache_options(&[]);
        let mut options = Vec::new();
        assert_eq!(
            resolved_target(&stream, &cache, &mut options),
            stream.media_url
        );
        assert!(options.contains(&("cache-pause-initial", "yes".into())));
        assert!(!options.iter().any(|(name, _)| *name == "pause"));

        let audio = "https://cdn.example/track.m4a";
        stream.audio_url = Some(audio.to_owned());
        options.clear();
        let target = resolved_target(&stream, &cache, &mut options);
        assert!(target.starts_with("edl://"));
        assert!(options.contains(&("force-media-title", "YouTube".into())));
        assert!(!options.iter().any(|(name, _)| *name == "audio-file"));

        for (page, live, duration) in [
            ("https://youtube.com/live/fixture0001", true, Some(60.0)),
            ("https://youtu.be/fixture0001", false, None),
            ("https://youtube.com.example/watch", false, Some(60.0)),
        ] {
            stream.original_url = page.into();
            stream.is_live = live;
            stream.duration = duration;
            options.clear();
            assert_eq!(
                resolved_target(&stream, &cache, &mut options),
                stream.media_url
            );
            assert_eq!(options, [("audio-file", audio.to_owned())]);
        }
    }

    #[test]
    fn youtube_cache_respects_explicit_startup_choices() {
        assert!(youtube_cache_options(&[("cache".into(), "no".into())]).is_empty());
        assert_eq!(
            youtube_cache_options(&[("cache-pause".into(), "no".into())]),
            [("cache", "yes".to_owned())]
        );
        let options = youtube_cache_options(&[
            ("cache".into(), "auto".into()),
            ("cache-pause-wait".into(), "0.5".into()),
            ("demuxer-max-bytes".into(), "4000000".into()),
        ]);
        assert_eq!(options, [("cache-pause-initial", "yes".to_owned())]);
        assert!(
            youtube_cache_options(&[
                ("cache".into(), "yes".into()),
                ("cache-pause-initial".into(), "no".into()),
                ("cache-pause-wait".into(), "2".into()),
            ])
            .is_empty()
        );
    }

    #[test]
    fn jellyfin_buffers_both_directions_without_spooling_or_delaying_startup() {
        let options = jellyfin_cache_options(&[]);
        for (name, value) in [
            ("cache", "yes"),
            ("cache-secs", "20"),
            ("demuxer-max-bytes", "134217728"),
            ("demuxer-max-back-bytes", "67108864"),
            ("cache-pause-initial", "no"),
            ("cache-on-disk", "no"),
        ] {
            assert!(options.contains(&(name, value.to_owned())));
        }
        let tuned = jellyfin_cache_options(&[
            ("cache".into(), "no".into()),
            ("demuxer-max-bytes".into(), "8388608".into()),
            ("cache-on-disk".into(), "yes".into()),
        ]);
        assert!(
            !tuned
                .iter()
                .any(|(name, _)| matches!(*name, "cache" | "demuxer-max-bytes"))
        );
        assert!(tuned.contains(&("cache-on-disk", "no".into())));
    }

    #[test]
    fn shell_options_follow_and_override_the_session_defaults() {
        let config = SessionConfig {
            schema_version: crate::protocol::SCHEMA_VERSION,
            app: AppIdentity {
                name: "OK Player".to_owned(),
                platform: okp_core::app::Platform::MacOs,
            },
            data_dir: "/data".into(),
            config_dir: "/config".into(),
            cache_dir: "/cache".into(),
            hwdec: None,
            mpv_options: vec![MpvOption {
                name: "input-vo-keyboard".to_owned(),
                value: "yes".to_owned(),
            }],
            shell_commands: Vec::new(),
        };
        let options = engine_options(&config);
        let last = options
            .iter()
            .rposition(|(name, _)| name == "input-vo-keyboard")
            .expect("the shell option is passed on");
        assert_eq!(options[last].1, "yes");
        assert_eq!(last, options.len() - 1, "shell options come last and win");
        assert!(options.contains(&("input-default-bindings".to_owned(), "no".to_owned())));
    }

    #[test]
    fn seek_flags_cover_mode_and_precision() {
        assert_eq!(
            seek_flags(SeekMode::Relative, SeekPrecision::Keyframe),
            "relative+keyframes"
        );
        assert_eq!(
            seek_flags(SeekMode::Absolute, SeekPrecision::Exact),
            "absolute+exact"
        );
    }

    #[test]
    fn youtube_vod_direct_streams_wrap_into_okpyt_edl_while_manifests_and_other_hosts_keep_original_url()
     {
        let vod = okp_core::url_resolver::parse_yt_dlp_json(
            r#"{"duration":60,"requested_formats":[
                {"url":"https://v1.googlevideo.com/videoplayback?itag=299","vcodec":"avc1","acodec":"none","ext":"mp4","filesize":1000},
                {"url":"https://v2.googlevideo.com/videoplayback?itag=140","vcodec":"none","acodec":"mp4a","ext":"m4a","filesize":500}
            ]}"#,
            "https://youtu.be/fixture0001",
        )
        .unwrap();
        let cache = youtube_cache_options(&[]);
        let stream = youtube_stream_options(&[]);
        let mut options = Vec::new();
        let (target, uris) = resolved_engine_target(
            &vod,
            &cache,
            &stream,
            &mut options,
            None,
            None,
            Some("mpv 0.41.0"),
            None,
        );
        assert!(target.starts_with("edl://"));
        assert!(target.contains("okpyt://"));
        assert_eq!(uris.len(), 2);
        okp_core::youtube_stream::cancel_handoffs(&uris);
        assert!(options.contains(&("load-unsafe-playlists", "yes".into())));
        assert!(options.contains(&("demuxer-lavf-o", "protocol_whitelist=okp_none".into())));
        assert!(options.contains(&("demuxer-max-bytes", "134217728".into())));
        assert!(options.contains(&("demuxer-max-back-bytes", "67108864".into())));
        assert!(options.contains(&("cache-on-disk", "no".into())));

        for version in [Some("mpv 0.36.0"), Some("0.39.0"), None] {
            options.clear();
            let (_, uris) = resolved_engine_target(
                &vod,
                &cache,
                &stream,
                &mut options,
                None,
                None,
                version,
                None,
            );
            okp_core::youtube_stream::cancel_handoffs(&uris);
            assert!(!options.iter().any(|(k, _)| *k == "load-unsafe-playlists"));
        }
        let hls = okp_core::url_resolver::parse_yt_dlp_json(
            r#"{"duration":60,"url":"https://manifest.googlevideo.com/api/manifest/hls_playlist/index.m3u8"}"#,
            "https://youtu.be/fixture0001",
        )
        .unwrap();
        options.clear();
        let (hls_target, hls_uris) = resolved_engine_target(
            &hls,
            &cache,
            &stream,
            &mut options,
            None,
            Some("scope-a"),
            Some("mpv 0.41.0"),
            None,
        );
        assert_eq!(hls_target, hls.media_url);
        assert!(hls_uris.is_empty());
        assert!(!hls_target.contains("okpyt://"));
        assert!(!options.iter().any(|(k, _)| *k == "load-unsafe-playlists"));
        assert!(!options.iter().any(|(k, _)| *k == "demuxer-lavf-o"));

        let arbitrary = okp_core::url_resolver::parse_yt_dlp_json(
            r#"{"duration":60,"requested_formats":[
                {"url":"https://cdn.example.invalid/googlevideo.com/v.mp4","vcodec":"avc1","acodec":"none","ext":"mp4","filesize":1000},
                {"url":"https://cdn.example.invalid/googlevideo.com/a.m4a","vcodec":"none","acodec":"mp4a","ext":"m4a","filesize":500}
            ]}"#,
            "https://youtu.be/fixture0001",
        )
        .unwrap();
        options.clear();
        let (arb_target, arb_uris) = resolved_engine_target(
            &arbitrary,
            &cache,
            &stream,
            &mut options,
            None,
            Some("scope-a"),
            Some("mpv 0.41.0"),
            None,
        );
        assert!(arb_uris.is_empty());
        assert!(!arb_target.contains("okpyt://"));
        assert!(!options.iter().any(|(k, _)| *k == "load-unsafe-playlists"));
        assert!(!options.iter().any(|(k, _)| *k == "demuxer-lavf-o"));
    }
}

#[cfg(test)]
mod youtube_vod;
