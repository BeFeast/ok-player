//! Engine-owning shells drive the same YouTube transport and recovery policy as Session.
use super::{ResolveCompletion, SessionUrlResolver};
use crate::engine::{prepare_resolved_load, youtube_cache_options, youtube_stream_options};
use okp_core::url_resolver::UrlResolveError;
use okp_core::youtube_stream::{self, GuestStart};
use okp_mpv::{EntryEvent, Mpv, MpvError, MpvEvent, PlaybackState};
use std::time::Instant;

#[derive(PartialEq)]
pub(crate) enum StreamRecovery {
    Guest,
    Resolve,
    Unavailable,
}

impl SessionUrlResolver {
    /// An existing guest race wins before a cache retry or a fresh resolution.
    /// Authentication, refusal budgets and fallback order belong to the resolver.
    pub(crate) fn recover_stream(
        &mut self,
        url: &str,
        interrupted: bool,
        refused: bool,
    ) -> StreamRecovery {
        if self.fall_back_from_guest(url) {
            return StreamRecovery::Guest;
        }
        let retry = if refused {
            self.retry_after_engine_refusal(url)
        } else {
            self.retry_after_engine_failure(url)
        };
        if retry || (interrupted && self.retry_interrupted_vod(url)) {
            StreamRecovery::Resolve
        } else {
            StreamRecovery::Unavailable
        }
    }
}

impl ResolveCompletion {
    pub(crate) fn reject_repeated_track(
        &mut self,
        resolver: &mut SessionUrlResolver,
        video: &str,
        audio: Option<&str>,
    ) {
        if let Ok(replacement) = &self.outcome
            && (video == replacement.media_url
                || audio.is_some_and(|a| Some(a) == replacement.audio_url.as_deref()))
        {
            okp_core::open_trace::mark("youtube replacement repeated refused track");
            resolver.forget_refused_stream(&self.original_url);
            self.outcome = Err(UrlResolveError::Failed {
                detail: "YouTube did not provide a replacement for the unavailable stream.".into(),
            });
        }
    }
}

/// A clean demuxer EOF is not enough to complete a finite network video.
#[derive(Debug, PartialEq)]
pub enum VodEnd {
    Complete,
    Recovering,
    Truncated,
}

#[derive(Default)]
struct Active {
    page: String,
    video: String,
    audio: Option<String>,
    uris: Vec<String>,
    entry: Option<i64>,
    request_id: u64,
    start: Option<GuestStart>,
    loaded_event: Option<MpvEvent>,
    loaded: bool,
    vod: bool,
    paused: bool,
    last_position: Option<f64>,
    last_seek: Option<Instant>,
    refused: bool,
    recovering: bool,
    used: bool,
}

impl Drop for Active {
    fn drop(&mut self) {
        youtube_stream::cancel_handoffs(&self.uris);
    }
}

/// Handle owned alongside an existing Mpv instance. Replacing a logical
/// source drops its physical URLs, outstanding callbacks and refusal budget.
#[derive(Default)]
pub struct ResolvedPlayback {
    mpv_version: Option<String>,
    scope: Option<String>,
    active: Active,
}

impl ResolvedPlayback {
    /// Capture immutable runtime information before the render loop starts.
    pub fn configure(&mut self, mpv: &Mpv, cache_dir: &std::path::Path) {
        self.clear();
        self.mpv_version = mpv.runtime_versions().0;
        self.scope = Some(okp_core::sha256sums::sha256_hex(
            cache_dir.as_os_str().as_encoded_bytes(),
        ));
    }

    pub fn clear(&mut self) {
        self.active = Active::default();
    }

    pub fn seeked(&mut self) {
        self.active.last_seek = Some(Instant::now());
    }

    #[must_use]
    pub fn is_youtube_vod(&self) -> bool {
        self.active.vod
    }

    #[must_use]
    pub fn recovering(&self) -> bool {
        self.active.recovering
    }

    /// A renewed stream must use the latest position, including any seek
    /// made while the extractor was working under a playable prefix.
    pub fn prepare_retry(
        &mut self,
        resolver: &mut SessionUrlResolver,
        completion: &mut ResolveCompletion,
    ) {
        let active = &self.active;
        if !active.recovering || active.page != completion.original_url {
            return;
        }
        completion.resume_from = active.last_position.or(completion.resume_from);
        if active.refused {
            completion.reject_repeated_track(resolver, &active.video, active.audio.as_deref());
        }
    }

    /// Return the exact engine identity (possibly an EDL of opaque callback
    /// URIs). History and queue continue to own the original page.
    pub fn load(
        &mut self,
        mpv: &Mpv,
        resolver: &SessionUrlResolver,
        completion: &mut ResolveCompletion,
    ) -> Result<Option<String>, MpvError> {
        let Ok(resolved) = &completion.outcome else {
            return Ok(None);
        };
        let used = self.active.used;
        self.clear();
        let isolated = resolver.private
            || completion.signed_in
            || resolver.external_cookies.is_some()
            || resolver.session_po_token.is_some();
        let mut plan = prepare_resolved_load(
            mpv,
            resolved,
            completion.resume_from,
            self.scope.as_deref().filter(|_| !isolated),
            self.mpv_version.as_deref(),
            (!isolated)
                .then(|| completion.probed_tracks.take())
                .flatten(),
            !used && resolver.checking_guest_start(),
            &youtube_cache_options(&resolver.mpv_options),
            &youtube_stream_options(&resolver.mpv_options),
        );
        plan.options.push(("ytdl", "no".into()));
        mpv.set_media_source(None);
        okp_core::open_trace::mark("mpv loadfile");
        let entry = match mpv.load_with_file_options(&plan.target, &plan.options) {
            Ok(entry) => entry,
            Err(err) => {
                youtube_stream::cancel_handoffs(&plan.uris);
                return Err(err);
            }
        };
        self.active = Active {
            page: completion.original_url.clone(),
            video: resolved.media_url.clone(),
            audio: resolved.audio_url.clone(),
            uris: plan.uris,
            entry,
            request_id: completion.request_id,
            start: plan.held.then_some(GuestStart::Loading),
            loaded_event: None,
            loaded: false,
            vod: resolved.is_youtube_vod(),
            paused: false,
            last_position: completion.resume_from,
            last_seek: None,
            refused: false,
            recovering: false,
            used,
        };
        Ok(Some(plan.target))
    }

    fn observe(&mut self, playback: PlaybackState) {
        let active = &mut self.active;
        // An unload can reset seekable before EOF reaches the shell. A
        // sample with no duration must not erase the last valid position.
        if !active.loaded || !active.vod || playback.duration.is_none() {
            return;
        }
        if playback.seekable == Some(false) {
            active.last_position = None;
        } else if let Some(t) = playback.time_pos.filter(|t| t.is_finite() && *t >= 0.0) {
            active.last_position = Some(t);
            active.paused = playback.paused;
        }
    }

    fn recover(&mut self, resolver: &mut SessionUrlResolver, refused: bool) -> bool {
        let active = &mut self.active;
        if active.used || !active.vod {
            return false;
        }
        match resolver.recover_stream(&active.page, true, false) {
            StreamRecovery::Guest => {}
            StreamRecovery::Resolve => resolver.start_when_ready(
                active.page.clone(),
                active.last_position,
                active.request_id,
            ),
            StreamRecovery::Unavailable => return false,
        }
        active.used = true;
        active.recovering = true;
        active.refused = refused;
        true
    }

    /// Called for an EOF of the current source after codec diagnostics.
    pub fn end(&mut self, resolver: &mut SessionUrlResolver, last_duration: Option<f64>) -> VodEnd {
        let active = &self.active;
        if !active.vod
            || !active.loaded
            || active.paused
            || !youtube_stream::premature_vod_end(
                active.last_position,
                last_duration,
                active.last_seek,
            )
        {
            return VodEnd::Complete;
        }
        if self.recover(resolver, false) {
            VodEnd::Recovering
        } else {
            VodEnd::Truncated
        }
    }

    /// Poll on the shell's lifecycle tick. Hold only the speculative guest's
    /// FileLoaded event so History cannot start on an already rejected URL.
    pub fn take_events(&mut self, mpv: &Mpv, resolver: &mut SessionUrlResolver) -> Vec<MpvEvent> {
        self.fold_events(
            mpv.take_lifecycle_events_with_entries(),
            mpv.observed_playback_state(),
            resolver,
            || mpv.set_paused(false).is_ok(),
            || {
                let _ = mpv.stop_sync();
            },
        )
    }

    fn fold_events(
        &mut self,
        events: Vec<EntryEvent>,
        playback: PlaybackState,
        resolver: &mut SessionUrlResolver,
        release: impl FnOnce() -> bool,
        stop: impl FnOnce(),
    ) -> Vec<MpvEvent> {
        self.observe(playback);
        let mut out = Vec::new();
        for entry in events {
            let event = entry.event;
            let reply = matches!(
                event,
                MpvEvent::CommandReply { .. } | MpvEvent::ScreenshotRawReply { .. }
            );
            if !reply
                && (resolver.is_resolving()
                    || entry
                        .playlist_entry_id
                        .zip(self.active.entry)
                        .is_some_and(|(id, load)| id < load))
            {
                continue;
            }
            if matches!(event, MpvEvent::FileLoaded { .. }) {
                if let Some(start) = &mut self.active.start {
                    start.loaded(Instant::now());
                    self.active.loaded_event = Some(event);
                    continue;
                }
                self.active.loaded = true;
                resolver.current_file_loaded();
            }
            out.push(event);
        }
        self.observe(playback);
        let held = self.active.start.is_some();
        if !self.active.used
            && !resolver.is_resolving()
            && (held || !playback.paused)
            && youtube_stream::handoff_refusal(&self.active.uris).is_some()
            && (held
                || !resolver.waiting_for_guest_replacement()
                || playback.cache_duration.is_none_or(|s| s <= 2.0))
            && self.recover(resolver, true)
        {
            if held {
                self.active.start = None;
                self.active.loaded_event = None;
                youtube_stream::cancel_handoffs(&self.active.uris);
                stop();
            }
        } else if !resolver.is_resolving()
            && let Some(start) = &mut self.active.start
            && start.ready(Instant::now(), playback.paused, release)
        {
            self.active.start = None;
            self.active.loaded = true;
            resolver.current_file_loaded();
            out.extend(self.active.loaded_event.take());
        }
        out
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use okp_core::url_resolver::parse_yt_dlp_json;
    use std::sync::Arc;

    const PAGE: &str = "https://www.youtube.com/watch?v=fixture0011";

    fn playing() -> ResolvedPlayback {
        let mut playback = ResolvedPlayback::default();
        playback.active.page = PAGE.into();
        playback.active.vod = true;
        playback.active.loaded = true;
        playback.observe(PlaybackState {
            duration: Some(1800.0),
            time_pos: Some(41.25),
            seekable: Some(true),
            ..Default::default()
        });
        playback.observe(PlaybackState::default());
        playback
    }

    #[test]
    fn shell_premature_eof_keeps_the_latest_position_and_spends_one_retry() {
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), vec![]);
        let stream = parse_yt_dlp_json(
            r#"{"title":"Video","duration":1800,"url":"https://cdn.example.org/renewed.mp4","vcodec":"av01","acodec":"opus"}"#,
            PAGE
        ).unwrap();
        resolver.stage_guest_fallback(stream, 7, Some(2.0));
        let mut playback = playing();
        playback.observe(PlaybackState {
            seekable: Some(false),
            ..Default::default()
        });
        assert_eq!(
            playback.end(&mut resolver, Some(1800.0)),
            VodEnd::Recovering
        );
        let mut replacement = resolver.poll().unwrap();
        playback.prepare_retry(&mut resolver, &mut replacement);
        assert_eq!(replacement.request_id, 7);
        assert_eq!(replacement.resume_from, Some(41.25));
        assert_eq!(playback.end(&mut resolver, Some(1800.0)), VodEnd::Truncated);
    }

    #[test]
    fn shell_discards_superseded_eof_but_delivers_command_replies() {
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), vec![]);
        let mut playback = playing();
        playback.active.entry = Some(5);
        let old = |event| EntryEvent {
            event,
            playlist_entry_id: Some(4),
        };
        let reply = MpvEvent::CommandReply {
            request_id: 12,
            error: 0,
        };
        let stale = MpvEvent::EndFile {
            reason: okp_mpv::EndFileReason::Eof,
            diagnostic_messages: Vec::new(),
            path: None,
            last_duration: Some(1800.0),
        };
        let output = playback.fold_events(
            vec![old(stale), old(reply.clone())],
            PlaybackState::default(),
            &mut resolver,
            || panic!(),
            || panic!(),
        );
        assert_eq!(output, vec![reply]);
    }

    #[test]
    fn shell_guest_refusal_before_file_loaded_never_releases_audio_or_starts_history() {
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), vec![]);
        let stream = parse_yt_dlp_json(
            r#"{"title":"Video","duration":1800,"url":"https://cdn.example.org/renewed.mp4","vcodec":"av01","acodec":"opus"}"#,
            PAGE
        ).unwrap();
        resolver.stage_guest_fallback(stream, 7, None);
        let mut playback = ResolvedPlayback::default();
        playback.active.page = PAGE.into();
        playback.active.start = Some(GuestStart::Loading);
        playback.active.vod = true;
        playback.active.entry = Some(5);
        // A blocked origin records a terminal refusal without opening a socket.
        let uri = youtube_stream::register_handoff(youtube_stream::StreamSpec {
            url: "https://cdn.example.org/rejected.mp4".into(),
            user_agent: None,
            referrer: None,
            content_length: None,
            is_audio: false,
            private: true,
            ext_hint: None,
            cache_scope: None,
            resume_fraction: None,
            allow_test_loopback: false,
        });
        playback.active.uris.push(uri);
        let mut stopped = false;
        let output = playback.fold_events(
            vec![EntryEvent {
                event: MpvEvent::FileLoaded {
                    video_dimensions: None,
                },
                playlist_entry_id: Some(5),
            }],
            PlaybackState {
                paused: true,
                ..Default::default()
            },
            &mut resolver,
            || panic!("released rejected audio"),
            || {
                stopped = true;
            },
        );
        assert!(output.is_empty());
        assert!(stopped && playback.recovering());
        assert!(resolver.poll().unwrap().outcome.is_ok());
    }

    #[test]
    fn shell_tail_seek_pause_and_unseekable_are_not_premature_eof() {
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), vec![]);
        let mut playback = playing();
        assert_eq!(playback.end(&mut resolver, Some(44.0)), VodEnd::Complete);
        playback.seeked();
        assert_eq!(playback.end(&mut resolver, Some(1800.0)), VodEnd::Complete);
        for (paused, seekable) in [(true, true), (false, false)] {
            let mut playback = playing();
            playback.observe(PlaybackState {
                paused,
                time_pos: Some(55.0),
                duration: Some(1800.0),
                seekable: Some(seekable),
                ..Default::default()
            });
            assert_eq!(playback.end(&mut resolver, Some(1800.0)), VodEnd::Complete);
        }
    }
}
