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
        refusal: Option<u16>,
    ) -> StreamRecovery {
        if refusal == Some(403) && self.retry_guest_403_in_parallel(url) {
            return StreamRecovery::Resolve;
        }
        if self.fall_back_from_guest(url) {
            return StreamRecovery::Guest;
        }
        let retry = if refusal.is_some() {
            self.retry_after_engine_refusal(url)
        } else {
            self.retry_after_engine_failure(url) || (interrupted && self.retry_interrupted_vod(url))
        };
        if retry {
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
    loaded_event: Option<EntryEvent>,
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

    #[must_use]
    pub fn active_entry(&self) -> Option<i64> {
        self.active.entry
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

    fn recover(&mut self, resolver: &mut SessionUrlResolver, refusal: Option<u16>) -> bool {
        let active = &mut self.active;
        if active.used || !active.vod {
            return false;
        }
        match resolver.recover_stream(&active.page, true, refusal) {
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
        active.refused = refusal.is_some();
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
        if self.recover(resolver, None) {
            VodEnd::Recovering
        } else {
            VodEnd::Truncated
        }
    }

    /// Poll on the shell's lifecycle tick. Hold only the speculative guest's
    /// FileLoaded event so History cannot start on an already rejected URL.
    /// Each event keeps its libmpv `playlist_entry_id`.
    pub fn take_entry_events(
        &mut self,
        mpv: &Mpv,
        resolver: &mut SessionUrlResolver,
    ) -> Vec<EntryEvent> {
        self.fold_entry_events(
            mpv.take_lifecycle_events_with_entries(),
            mpv.observed_playback_state(),
            resolver,
            || mpv.set_paused(false).is_ok(),
            || {
                let _ = mpv.stop_sync();
            },
        )
    }

    #[cfg(test)]
    fn fold_events(
        &mut self,
        events: Vec<EntryEvent>,
        playback: PlaybackState,
        resolver: &mut SessionUrlResolver,
        release: impl FnOnce() -> bool,
        stop: impl FnOnce(),
    ) -> Vec<MpvEvent> {
        self.fold_entry_events(events, playback, resolver, release, stop)
            .into_iter()
            .map(|entry| entry.event)
            .collect()
    }

    fn fold_entry_events(
        &mut self,
        events: Vec<EntryEvent>,
        playback: PlaybackState,
        resolver: &mut SessionUrlResolver,
        release: impl FnOnce() -> bool,
        stop: impl FnOnce(),
    ) -> Vec<EntryEvent> {
        self.observe(playback);
        let mut out = Vec::new();
        for entry in events {
            let reply = matches!(
                entry.event,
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
            if matches!(entry.event, MpvEvent::FileLoaded { .. }) {
                if let Some(start) = &mut self.active.start {
                    start.loaded(Instant::now());
                    self.active.loaded_event = Some(entry);
                    continue;
                }
                self.active.loaded = true;
                resolver.current_file_loaded();
            }
            out.push(entry);
        }
        self.observe(playback);
        let held = self.active.start.is_some();
        if !self.active.used
            && !resolver.is_resolving()
            && (held || !playback.paused)
            && let Some(code) = youtube_stream::handoff_refusal(&self.active.uris)
            && (held
                || (code == 403 && resolver.can_retry_guest_403_in_parallel(&self.active.page))
                || !resolver.waiting_for_guest_replacement()
                || playback.cache_duration.is_none_or(|s| s <= 2.0))
            && self.recover(resolver, Some(code))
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

    fn wait_for_resolve(resolver: &mut SessionUrlResolver) -> ResolveCompletion {
        let deadline = Instant::now() + crate::WAIT_LIMIT;
        loop {
            if let Some(done) = resolver.poll() {
                return done;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for resolver completion"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn write_fake_yt_dlp(dir: &std::path::Path, body: &str) -> std::path::PathBuf {
        let script = dir.join("yt-dlp");
        okp_test_fixtures::write_executable(&script, body);
        script
    }

    fn register_refused_handoff() -> String {
        // A non-googlevideo origin records an immediate terminal refusal in
        // `youtube_stream::handoff_refusal` without opening a socket.
        youtube_stream::register_handoff(youtube_stream::StreamSpec {
            url: "https://cdn.example.org/refused.mp4".into(),
            user_agent: None,
            referrer: None,
            content_length: None,
            is_audio: false,
            private: true,
            ext_hint: None,
            cache_scope: None,
            resume_fraction: None,
            allow_test_loopback: false,
        })
    }

    #[test]
    fn shell_handoff_refusal_advances_access_step_instead_of_repeating_default() {
        let dir = tempfile::tempdir().unwrap();
        let expire = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 6 * 60 * 60;
        let script = write_fake_yt_dlp(
            dir.path(),
            &format!(
                r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
printf '%s\n' "$*" >> calls
case "$*" in
    *--extractor-args*tv_embedded*android_sdkless*)
        printf '%s\n' '{{"title":"Recovered","duration":1800,"url":"http://127.0.0.1:9/recovered.mp4?expire={expire}","vcodec":"av01","acodec":"opus"}}'
        ;;
    *)
        if [ -f refused_once ]; then
            echo 'ERROR: [youtube] fixture0011: Sign in to confirm you are not a bot.' >&2
            exit 1
        fi
        touch refused_once
        printf '%s\n' '{{"title":"Initial","duration":1800,"url":"http://127.0.0.1:9/initial.mp4?expire={expire}","vcodec":"av01","acodec":"opus"}}'
        ;;
esac
"#
            ),
        );
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), vec![]);
        resolver
            .configure(
                okp_core::url_resolver::UrlResolverMode::Executable,
                Some(script.to_string_lossy().into_owned()),
                Some(3000),
            )
            .unwrap();
        resolver.start(script, PAGE.to_owned(), None, 11);
        let initial = wait_for_resolve(&mut resolver);
        let initial_stream = initial.outcome.unwrap();
        assert_eq!(initial_stream.title.as_deref(), Some("Initial"));
        assert_eq!(resolver.cached_streams(), 1);

        let mut playback = playing();
        playback.active.video = initial_stream.media_url;
        playback.active.request_id = 11;
        playback.active.uris.push(register_refused_handoff());

        let _ = playback.fold_events(
            vec![],
            PlaybackState {
                duration: Some(1800.0),
                time_pos: Some(41.25),
                seekable: Some(true),
                paused: false,
                ..Default::default()
            },
            &mut resolver,
            || panic!("unexpected guest release"),
            || panic!("unexpected guest stop"),
        );
        assert!(playback.recovering());
        assert_eq!(
            resolver.cached_streams(),
            0,
            "refused stream must be evicted from cache before re-resolving"
        );
        let mut recovered = wait_for_resolve(&mut resolver);
        playback.prepare_retry(&mut resolver, &mut recovered);
        let recovered_stream = recovered
            .outcome
            .expect("refusal must recover via next step");
        assert_eq!(recovered_stream.title.as_deref(), Some("Recovered"));
        assert_eq!(recovered.resume_from, Some(41.25));

        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
        let lines: Vec<&str> = calls.lines().collect();
        assert_eq!(
            lines.len(),
            2,
            "expected Default open + AlternativeClients recovery without repeating Default: {lines:?}"
        );
        assert!(
            lines[1].contains("tv_embedded") && lines[1].contains("android_sdkless"),
            "handoff refusal must advance to AlternativeClients: {}",
            lines[1]
        );

        // Negative control: a second refusal on the replacement stream is terminal.
        playback.active.recovering = false;
        playback.active.uris = vec![register_refused_handoff()];
        let _ = playback.fold_events(
            vec![],
            PlaybackState {
                duration: Some(1800.0),
                time_pos: Some(42.0),
                seekable: Some(true),
                paused: false,
                ..Default::default()
            },
            &mut resolver,
            || panic!("unexpected guest release"),
            || panic!("unexpected guest stop"),
        );
        assert!(
            !playback.recovering() && !resolver.is_resolving(),
            "second refusal must not loop re-resolves"
        );
    }

    #[test]
    fn shell_handoff_refusal_in_private_session_allows_ephemeral_guest_without_cache_or_cookies() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let yt_spec = okp_core::managed_tools::ToolSpec::yt_dlp().unwrap();
        let managed =
            okp_core::managed_tools::ManagedTool::new(dir.path(), yt_spec).executable_path();
        std::fs::create_dir_all(managed.parent().unwrap()).unwrap();
        std::fs::write(
            dir.path().join("tools").join("yt-dlp").join("state.json"),
            r#"{"checked_at":4102444800}"#,
        )
        .unwrap();
        if let Some(deno_spec) = okp_core::managed_tools::ToolSpec::deno() {
            let deno =
                okp_core::managed_tools::ManagedTool::new(dir.path(), deno_spec).executable_path();
            std::fs::create_dir_all(deno.parent().unwrap()).unwrap();
            write_fake_yt_dlp(deno.parent().unwrap(), "#!/bin/sh\nexit 0\n");
            std::fs::rename(deno.parent().unwrap().join("yt-dlp"), &deno).unwrap();
            std::fs::write(
                dir.path().join("tools").join("deno").join("state.json"),
                r#"{"checked_at":4102444800}"#,
            )
            .unwrap();
        }
        let expire = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 6 * 60 * 60;
        write_fake_yt_dlp(
            managed.parent().unwrap(),
            &format!(
                r#"#!/bin/sh
printf '%s\n' "$*" >> "{calls}"
if [ -f "{flag}" ]; then
    echo 'ERROR: [youtube] fixture0011: Sign in to confirm you are not a bot.' >&2
    exit 1
fi
printf '%s\n' '{{"title":"Initial","duration":1800,"url":"http://127.0.0.1:9/initial.mp4?expire={expire}","vcodec":"av01","acodec":"opus"}}'
"#,
                calls = dir.path().join("calls").display(),
                flag = dir.path().join("botwall").display(),
            ),
        );
        // `write_fake_yt_dlp` writes `yt-dlp`; rename to the exact managed entry name.
        std::fs::rename(managed.parent().unwrap().join("yt-dlp"), &managed).unwrap();

        let shared_hits = Arc::new(AtomicUsize::new(0));
        let ephemeral_hits = Arc::new(AtomicUsize::new(0));
        let shared_seen = Arc::clone(&shared_hits);
        let ephemeral_seen = Arc::clone(&ephemeral_hits);
        let allow_ephemeral_reply = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ephemeral_enabled = Arc::clone(&allow_ephemeral_reply);
        let guest_stream = parse_yt_dlp_json(
            &format!(
                r#"{{"title":"Ephemeral Guest","duration":1800,"requested_formats":[{{"url":"http://127.0.0.1:9/guest-v.mp4?expire={expire}","vcodec":"av01","acodec":"none"}},{{"url":"http://127.0.0.1:9/guest-a.m4a?expire={expire}","vcodec":"none","acodec":"opus"}}]}}"#
            ),
            PAGE,
        )
        .unwrap();

        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), vec![]);
        resolver.set_data_dir(Some(dir.path().to_path_buf()));
        resolver.configure_access(false, true);
        resolver.set_private(true);
        resolver.set_external_cookies(Some(okp_core::youtube_access::ExternalCookies::Browser(
            "firefox".to_owned(),
        )));
        resolver.set_guest_resolvers(
            Some(Arc::new(move |_, _, _| {
                shared_seen.fetch_add(1, Ordering::AcqRel);
                None
            })),
            Some(Arc::new(move |_, _, _| {
                if !ephemeral_enabled.load(Ordering::Acquire) {
                    return None;
                }
                ephemeral_seen.fetch_add(1, Ordering::AcqRel);
                Some(guest_stream.clone())
            })),
        );

        resolver.start(managed, PAGE.to_owned(), None, 21);
        let initial = wait_for_resolve(&mut resolver);
        assert_eq!(initial.outcome.unwrap().title.as_deref(), Some("Initial"));
        assert_eq!(resolver.cached_streams(), 0);

        // Now bot-wall the extractor and simulate a handoff refusal in Private Session.
        std::fs::write(dir.path().join("botwall"), "").unwrap();
        allow_ephemeral_reply.store(true, Ordering::Release);

        let mut playback = playing();
        playback.active.request_id = 21;
        playback.active.uris.push(register_refused_handoff());
        let _ = playback.fold_events(
            vec![],
            PlaybackState {
                duration: Some(1800.0),
                time_pos: Some(41.25),
                seekable: Some(true),
                paused: false,
                ..Default::default()
            },
            &mut resolver,
            || panic!("unexpected guest release"),
            || panic!("unexpected guest stop"),
        );
        assert!(playback.recovering());
        let recovered = wait_for_resolve(&mut resolver);
        assert_eq!(
            recovered
                .outcome
                .expect("ephemeral guest must rescue Private handoff refusal")
                .title
                .as_deref(),
            Some("Ephemeral Guest")
        );
        assert_eq!(
            shared_hits.load(Ordering::Acquire),
            0,
            "private session must never touch the shared-visitor guest lane"
        );
        assert_eq!(ephemeral_hits.load(Ordering::Acquire), 1);
        assert_eq!(resolver.cached_streams(), 0);
        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap_or_default();
        assert!(
            !calls.contains("--cookies"),
            "private session must never pass cookies: {calls}"
        );
    }

    /// Answers with the part of `file` that is asked for.
    fn range_host(file: Vec<u8>) -> u16 {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let Ok(mut socket) = socket else { return };
                let mut lines = BufReader::new(socket.try_clone().unwrap()).lines();
                let (mut from, mut to) = (0, file.len() - 1);
                while let Some(Ok(line)) = lines.next()
                    && !line.is_empty()
                {
                    let line = line.to_ascii_lowercase();
                    if let Some(range) = line.strip_prefix("range: bytes=") {
                        let (first, last) = range.split_once('-').unwrap();
                        from = first.parse().unwrap();
                        to = last.trim().parse().unwrap_or(to).min(to);
                    }
                }
                let part = file.get(from..=to).unwrap_or_default();
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\n\
                     Content-Range: bytes {from}-{to}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    file.len(),
                    part.len()
                );
                let _ = socket.write_all(head.as_bytes());
                let _ = socket.write_all(part);
            }
        });
        port
    }

    /// Repeat One of the Linux app (#1764): the same addresses go through the loader of this
    /// player once more, and every time the video plays to its end.
    #[test]
    fn a_stream_that_is_loaded_again_from_the_same_addresses_plays_to_its_end() {
        let samples = 8_000 * 2 * 2_u32;
        let mut sound = b"RIFF".to_vec();
        sound.extend((36 + samples).to_le_bytes());
        sound.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        sound.extend(8_000_u32.to_le_bytes());
        sound.extend(16_000_u32.to_le_bytes());
        sound.extend(b"\x02\0\x10\0data");
        sound.extend(samples.to_le_bytes());
        sound.resize(44 + samples as usize, 0);
        let port = range_host(sound);
        let stream = parse_yt_dlp_json(
            &format!(
                r#"{{"title":"Video","duration":2,"requested_formats":[{{"url":"http://127.0.0.1:{port}/v","vcodec":"avc1","acodec":"none"}},{{"url":"http://127.0.0.1:{port}/a","vcodec":"none","acodec":"opus"}}]}}"#
            ),
            PAGE,
        )
        .unwrap();
        let folder = tempfile::tempdir().unwrap();
        let silent = [("ao".to_owned(), "null".to_owned())];
        let mut mpv = Mpv::new_headless_with_options(&silent).expect("libmpv is required");
        mpv.start_event_pump();
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), vec![]);
        let mut playback = ResolvedPlayback::default();
        playback.configure(&mpv, folder.path());
        for round in 0..3 {
            playback.clear();
            let mut completion = ResolveCompletion {
                generation: 0,
                original_url: PAGE.to_owned(),
                resume_from: None,
                request_id: 1,
                outcome: Ok(stream.clone()),
                signed_in: false,
                probed_tracks: None,
            };
            let target = playback.load(&mpv, &resolver, &mut completion).unwrap();
            assert!(target.unwrap().contains("okpyt://"), "round {round}");
            let deadline = Instant::now() + std::time::Duration::from_secs(30);
            let ended = 'end: loop {
                assert!(Instant::now() < deadline, "round {round} never ended");
                for event in playback.take_entry_events(&mpv, &mut resolver) {
                    if let MpvEvent::EndFile {
                        reason,
                        last_duration,
                        ..
                    } = event.event
                    {
                        assert!(reason.is_eof(), "round {round}: {reason:?}");
                        break 'end last_duration;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            };
            assert_eq!(playback.end(&mut resolver, ended), VodEnd::Complete);
            let place = mpv.last_place().unwrap_or_default();
            assert!(place > 1.0, "round {round} played to {place} only");
        }
    }
}
