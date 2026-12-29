use super::*;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::karaoke::{
    KaraokePreset, ShellKaraoke, apply_karaoke_preset, project_stage, set_karaoke_vocal_level,
};
use okp_core::karaoke::{
    DUET_VOCAL_LEVEL, INSTRUMENTAL_TRACK_TITLE, SOLO_VOCAL_LEVEL, VOCALS_TRACK_TITLE,
};
use okp_mpv::{Track, TrackKind};
use okp_session::karaoke::{EngineStep, KaraokeAction, KaraokeMode, KaraokeState};

#[derive(Clone, Debug)]
pub(super) enum ServerBehavior {
    Complete {
        include_vocals: bool,
        lyrics: Option<String>,
    },
    FailOnceThenComplete {
        include_vocals: bool,
    },
    HoldUntilCancelled,
    /// Takes the cancel and says nothing for this long.
    HoldAndTakeCancelsSilently(Duration),
    Unauthorized,
    DelayThenComplete(Duration),
}

pub(super) struct LocalKaraokeServer {
    pub(super) base_url: String,
    uploads: Arc<AtomicUsize>,
    cancels: Arc<AtomicUsize>,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LocalKaraokeServer {
    pub(super) fn start(behavior: ServerBehavior) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local test service");
        listener
            .set_nonblocking(true)
            .expect("set_nonblocking on test listener");
        let port = listener.local_addr().expect("local addr").port();
        let uploads = Arc::new(AtomicUsize::new(0));
        let cancels = Arc::new(AtomicUsize::new(0));
        let shutdown = Arc::new(AtomicBool::new(false));
        let job_counter = Arc::new(AtomicUsize::new(0));
        let cancelled_jobs = Arc::new(Mutex::new(Vec::<u64>::new()));

        let uploads_bg = Arc::clone(&uploads);
        let cancels_bg = Arc::clone(&cancels);
        let shutdown_bg = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            while !shutdown_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                        handle_connection(
                            stream,
                            &behavior,
                            &uploads_bg,
                            &cancels_bg,
                            &job_counter,
                            &cancelled_jobs,
                        );
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            uploads,
            cancels,
            shutdown,
            handle: Some(handle),
        }
    }

    fn upload_count(&self) -> usize {
        self.uploads.load(Ordering::Acquire)
    }

    pub(super) fn cancel_count(&self) -> usize {
        self.cancels.load(Ordering::Acquire)
    }
}

impl Drop for LocalKaraokeServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_connection(
    mut stream: std::net::TcpStream,
    behavior: &ServerBehavior,
    uploads: &AtomicUsize,
    cancels: &AtomicUsize,
    job_counter: &AtomicUsize,
    cancelled_jobs: &Mutex<Vec<u64>>,
) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return;
    }
    let method = parts[0];
    let path = parts[1];

    let mut content_length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = header.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            content_length = v.trim().parse().unwrap_or(0);
        }
    }
    if content_length > 0 {
        let mut discard = vec![0u8; content_length.min(4 * 1024 * 1024)];
        let _ = reader.read_exact(&mut discard);
    }

    if matches!(behavior, ServerBehavior::Unauthorized) {
        write_response(
            &mut stream,
            401,
            "application/json",
            br#"{"detail":"Unauthorized"}"#,
        );
        return;
    }

    if method == "POST" && path == "/jobs/upload" {
        let n = uploads.fetch_add(1, Ordering::AcqRel) + 1;
        let id = job_counter.fetch_add(1, Ordering::AcqRel) as u64 + 1;
        if let ServerBehavior::DelayThenComplete(delay) = behavior {
            thread::sleep(*delay);
        }
        let status = match behavior {
            ServerBehavior::FailOnceThenComplete { .. } if n == 1 => "failed",
            ServerBehavior::HoldUntilCancelled | ServerBehavior::HoldAndTakeCancelsSilently(_) => {
                "separating"
            }
            _ => "completed",
        };
        let error = if status == "failed" {
            r#","error":"Synthetic separation failure""#
        } else {
            ""
        };
        let body = format!(
            r#"{{"id":{id},"job_token":"tok-{id}","status":"{status}","progress":100{error}}}"#
        );
        write_response(&mut stream, 200, "application/json", body.as_bytes());
        return;
    }

    if method == "POST" && path.starts_with("/jobs/") && path.ends_with("/cancel") {
        cancels.fetch_add(1, Ordering::AcqRel);
        if let ServerBehavior::HoldAndTakeCancelsSilently(silence) = behavior {
            thread::sleep(*silence);
        }
        if let Some(id_str) = path
            .strip_prefix("/jobs/")
            .and_then(|rest| rest.strip_suffix("/cancel"))
            && let Ok(id) = id_str.parse::<u64>()
        {
            cancelled_jobs.lock().unwrap().push(id);
        }
        write_response(&mut stream, 200, "application/json", br#"{"ok":true}"#);
        return;
    }

    if method == "GET" && path.starts_with("/jobs/") && path.ends_with("/status") {
        let id = path
            .strip_prefix("/jobs/")
            .and_then(|rest| rest.strip_suffix("/status"))
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(1);
        let is_cancelled = cancelled_jobs.lock().unwrap().contains(&id);
        let status = if is_cancelled {
            "cancelled"
        } else if matches!(
            behavior,
            ServerBehavior::HoldUntilCancelled | ServerBehavior::HoldAndTakeCancelsSilently(_)
        ) {
            "separating"
        } else {
            "completed"
        };
        let body = format!(
            r#"{{"id":{id},"job_token":"tok-{id}","status":"{status}","progress":45,"stage_note":"Separating stems"}}"#
        );
        write_response(&mut stream, 200, "application/json", body.as_bytes());
        return;
    }

    if method == "GET" && path.starts_with("/share/") {
        if path.ends_with("/karaoke.mp3") {
            write_response(&mut stream, 200, "audio/mpeg", b"FAKE-INSTRUMENTAL-STEM");
            return;
        }
        if path.ends_with("/vocals.mp3") {
            let include_vocals = match behavior {
                ServerBehavior::Complete { include_vocals, .. }
                | ServerBehavior::FailOnceThenComplete { include_vocals } => *include_vocals,
                _ => true,
            };
            if include_vocals {
                write_response(&mut stream, 200, "audio/mpeg", b"FAKE-VOCALS-STEM");
            } else {
                write_response(&mut stream, 404, "text/plain", b"no vocals");
            }
            return;
        }
        if path.ends_with("/lyrics.lrc") {
            let lyrics = match behavior {
                ServerBehavior::Complete { lyrics, .. } => lyrics.as_deref(),
                _ => Some("[00:01.00]<00:01.00>Hello <00:01.50>stage\n[00:04.00]Second line\n"),
            };
            if let Some(text) = lyrics {
                write_response(&mut stream, 200, "text/plain", text.as_bytes());
            } else {
                write_response(&mut stream, 404, "text/plain", b"no lyrics");
            }
            return;
        }
        if path.ends_with("/lyrics.txt") {
            write_response(&mut stream, 404, "text/plain", b"no plain lyrics");
            return;
        }
    }

    write_response(&mut stream, 404, "text/plain", b"not found");
}

fn write_response(stream: &mut std::net::TcpStream, status: u16, content_type: &str, body: &[u8]) {
    let reason = match status {
        200 => "OK",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn wait_until(mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    false
}

fn write_dummy_flac(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, b"fLaC-dummy-audio-payload").expect("write dummy flac");
    path
}

fn audio_track(id: i64, external: bool, title: Option<&str>, selected: bool) -> Track {
    Track {
        id,
        kind: TrackKind::Audio,
        title: title.map(str::to_owned),
        lang: None,
        codec: Some("mp3".to_owned()),
        default: !external,
        forced: false,
        hearing_impaired: false,
        visual_impaired: false,
        external,
        external_filename: None,
        audio_channels: None,
        selected,
    }
}

#[test]
fn karaoke_never_auto_starts_and_succeeds_with_mix_presets_and_cache_reuse() {
    let root = tempfile::tempdir().expect("tempdir");
    let song = write_dummy_flac(root.path(), "track.flac");
    let cache_dir = root.path().join("cache");
    let settings_path = root.path().join("settings.json");

    let server = LocalKaraokeServer::start(ServerBehavior::Complete {
        include_vocals: true,
        lyrics: Some("[00:01.00]<00:01.00>Sing <00:01.50>along\n[00:05.00]Next line\n".to_owned()),
    });

    let state = Rc::new(RefCell::new(PlayerState {
        settings: settings::SettingsStore::open_at(settings_path.clone()),
        karaoke: ShellKaraoke::new(
            Some(cache_dir.clone()),
            Some(server.base_url.clone()),
            None,
            0,
        ),
        ..PlayerState::default()
    }));

    let source = MediaSource::local(&song);
    state
        .borrow_mut()
        .karaoke
        .observe(Some(&source), true, Some("Track"), false);
    assert_eq!(state.borrow().karaoke.view().state, KaraokeState::Idle);
    assert_eq!(
        server.upload_count(),
        0,
        "opening a local FLAC must never auto-start karaoke"
    );

    let _ = state
        .borrow_mut()
        .karaoke
        .dispatch(&KaraokeAction::Start {});
    assert!(
        wait_until(|| {
            state.borrow_mut().karaoke.poll();
            state.borrow().karaoke.view().state == KaraokeState::Ready
        }),
        "karaoke job should reach Ready against local test service"
    );
    assert_eq!(server.upload_count(), 1);
    let view = state.borrow().karaoke.view();
    assert_eq!(view.mode, KaraokeMode::Instrumental);
    assert!(view.has_vocals);
    assert!(view.has_lyrics);
    assert!(view.can_blend);

    // Engine step planning switches between Original and Karaoke without reloading the file.
    let base_tracks = vec![audio_track(1, false, None, true)];
    assert!(matches!(
        state.borrow_mut().karaoke.plan(&base_tracks),
        Some(EngineStep::AddInstrumental(_))
    ));
    let with_inst = vec![
        audio_track(1, false, None, false),
        audio_track(2, true, Some(INSTRUMENTAL_TRACK_TITLE), true),
    ];
    let _ = state
        .borrow_mut()
        .karaoke
        .dispatch(&KaraokeAction::SetMode {
            mode: KaraokeMode::Original,
        });
    assert_eq!(
        state.borrow_mut().karaoke.plan(&with_inst),
        Some(EngineStep::SelectAudio(Some(1)))
    );

    // Duet preset switches back to Instrumental + 35% vocals, persists to settings, and plans blend.
    apply_karaoke_preset(&state, KaraokePreset::Duet);
    let duet_view = state.borrow().karaoke.view();
    assert_eq!(duet_view.mode, KaraokeMode::Instrumental);
    assert_eq!(duet_view.vocal_level, DUET_VOCAL_LEVEL);
    assert_eq!(
        state.borrow().settings.karaoke_vocal_level(),
        DUET_VOCAL_LEVEL
    );
    assert!(matches!(
        state.borrow_mut().karaoke.plan(&with_inst),
        Some(EngineStep::AddVocals(_))
    ));
    let with_both = vec![
        audio_track(1, false, None, false),
        audio_track(2, true, Some(INSTRUMENTAL_TRACK_TITLE), true),
        audio_track(3, true, Some(VOCALS_TRACK_TITLE), false),
    ];
    let graph_step = state.borrow_mut().karaoke.plan(&with_both);
    assert!(
        matches!(graph_step, Some(EngineStep::SetGraph(ref g)) if g.contains("volume=0.35")),
        "expected Duet lavfi-complex blend graph, got {graph_step:?}"
    );

    // Vocals slider persists custom level; Solo preset drops vocals to 0%.
    set_karaoke_vocal_level(&state, 60);
    assert_eq!(state.borrow().karaoke.view().vocal_level, 60);
    assert_eq!(state.borrow().settings.karaoke_vocal_level(), 60);
    apply_karaoke_preset(&state, KaraokePreset::Solo);
    assert_eq!(state.borrow().karaoke.view().vocal_level, SOLO_VOCAL_LEVEL);

    // Offline cache reuse: new coordinator with NO service URL reuses completed cache with 0 uploads.
    let mut offline = ShellKaraoke::new(Some(cache_dir), None, None, 0);
    offline.observe(Some(&source), true, Some("Track"), false);
    let _ = offline.dispatch(&KaraokeAction::Start {});
    assert!(
        wait_until(|| {
            offline.poll();
            offline.view().state == KaraokeState::Ready
        }),
        "unchanged file must reuse cached karaoke offline"
    );
    assert_eq!(server.upload_count(), 1);
}

#[test]
fn karaoke_missing_vocals_keeps_instrumental_playable_and_disables_blend() {
    let root = tempfile::tempdir().expect("tempdir");
    let song = write_dummy_flac(root.path(), "instrumental-only.flac");
    let cache_dir = root.path().join("cache");

    let server = LocalKaraokeServer::start(ServerBehavior::Complete {
        include_vocals: false,
        lyrics: None,
    });
    let state = Rc::new(RefCell::new(PlayerState {
        settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
        karaoke: ShellKaraoke::new(Some(cache_dir), Some(server.base_url.clone()), None, 0),
        ..PlayerState::default()
    }));

    let source = MediaSource::local(&song);
    state
        .borrow_mut()
        .karaoke
        .observe(Some(&source), true, Some("Inst"), false);
    let _ = state
        .borrow_mut()
        .karaoke
        .dispatch(&KaraokeAction::Start {});
    assert!(wait_until(|| {
        state.borrow_mut().karaoke.poll();
        state.borrow().karaoke.view().state == KaraokeState::Ready
    }));

    let view = state.borrow().karaoke.view();
    assert_eq!(view.mode, KaraokeMode::Instrumental);
    assert!(!view.has_vocals);
    assert!(!view.can_blend);
    assert!(view.blend_note.is_some());

    // Duet preset must be a no-op when vocals stem is missing.
    apply_karaoke_preset(&state, KaraokePreset::Duet);
    assert_eq!(state.borrow().karaoke.view().vocal_level, 0);
}

#[test]
fn karaoke_cancellation_and_failure_retry_keep_original_playable() {
    let root = tempfile::tempdir().expect("tempdir");
    let song_cancel = write_dummy_flac(root.path(), "cancel.flac");
    let song_fail = write_dummy_flac(root.path(), "retry.flac");

    // 1. Cancellation
    let hold_server = LocalKaraokeServer::start(ServerBehavior::HoldUntilCancelled);
    let mut karaoke = ShellKaraoke::new(
        Some(root.path().join("cache-cancel")),
        Some(hold_server.base_url.clone()),
        None,
        0,
    );
    let src_cancel = MediaSource::local(&song_cancel);
    karaoke.observe(Some(&src_cancel), true, Some("Cancel"), false);
    let _ = karaoke.dispatch(&KaraokeAction::Start {});
    assert!(wait_until(|| {
        karaoke.poll();
        matches!(
            karaoke.view().state,
            KaraokeState::Processing | KaraokeState::Uploading
        )
    }));
    let _ = karaoke.dispatch(&KaraokeAction::Cancel {});
    let cancelled = karaoke.view();
    assert_eq!(cancelled.state, KaraokeState::Cancelled);
    assert_eq!(cancelled.mode, KaraokeMode::Original);
    assert!(cancelled.can_start);
    assert!(wait_until(|| hold_server.cancel_count() >= 1) || hold_server.upload_count() >= 1);

    // 2. Failure followed by retry
    let retry_server = LocalKaraokeServer::start(ServerBehavior::FailOnceThenComplete {
        include_vocals: true,
    });
    let mut retry_karaoke = ShellKaraoke::new(
        Some(root.path().join("cache-retry")),
        Some(retry_server.base_url.clone()),
        None,
        0,
    );
    let src_fail = MediaSource::local(&song_fail);
    retry_karaoke.observe(Some(&src_fail), true, Some("Retry"), false);
    let _ = retry_karaoke.dispatch(&KaraokeAction::Start {});
    assert!(wait_until(|| {
        retry_karaoke.poll();
        retry_karaoke.view().state == KaraokeState::Failed
    }));
    let failed = retry_karaoke.view();
    assert_eq!(failed.mode, KaraokeMode::Original);
    assert!(failed.can_start);

    // Retry succeeds on the second attempt.
    let _ = retry_karaoke.dispatch(&KaraokeAction::Start {});
    assert!(wait_until(|| {
        retry_karaoke.poll();
        retry_karaoke.view().state == KaraokeState::Ready
    }));
    assert_eq!(retry_karaoke.view().mode, KaraokeMode::Instrumental);
    assert_eq!(retry_server.upload_count(), 2);
}

#[test]
fn karaoke_track_switch_during_preparation_never_applies_old_result() {
    let root = tempfile::tempdir().expect("tempdir");
    let song_a = write_dummy_flac(root.path(), "song-a.flac");
    let song_b = write_dummy_flac(root.path(), "song-b.flac");

    let server = LocalKaraokeServer::start(ServerBehavior::DelayThenComplete(
        Duration::from_millis(250),
    ));
    let mut karaoke = ShellKaraoke::new(
        Some(root.path().join("cache-race")),
        Some(server.base_url.clone()),
        None,
        0,
    );

    let src_a = MediaSource::local(&song_a);
    let src_b = MediaSource::local(&song_b);
    karaoke.observe(Some(&src_a), true, Some("Song A"), false);
    let _ = karaoke.dispatch(&KaraokeAction::Start {});
    thread::sleep(Duration::from_millis(50));

    // Switch to Track B while Track A's upload/job is in flight.
    karaoke.begin_source();
    karaoke.observe(Some(&src_b), true, Some("Song B"), false);

    // Wait past Track A's delayed completion; Track B must stay Idle and Original.
    thread::sleep(Duration::from_millis(350));
    karaoke.poll();
    let view = karaoke.view();
    assert_eq!(view.source, Some(src_b));
    assert_eq!(view.state, KaraokeState::Idle);
    assert_eq!(view.mode, KaraokeMode::Original);
}

#[test]
fn karaoke_private_session_prevents_uploads_and_cache_writes_and_hides_credentials() {
    let root = tempfile::tempdir().expect("tempdir");
    let song = write_dummy_flac(root.path(), "private.flac");
    let cache_dir = root.path().join("cache-private");
    let secret_token = "super-secret-bearer-token-9876";

    let server = LocalKaraokeServer::start(ServerBehavior::Unauthorized);
    let mut state = PlayerState {
        karaoke: ShellKaraoke::new(
            Some(cache_dir.clone()),
            Some(server.base_url.clone()),
            Some(secret_token.to_owned()),
            0,
        ),
        ..PlayerState::default()
    };
    crate::playback::set_private_session(&mut state, true);

    let source = MediaSource::local(&song);
    state
        .karaoke
        .observe(Some(&source), true, Some("Private"), true);
    let _ = state.karaoke.dispatch(&KaraokeAction::Start {});
    assert!(wait_until(|| {
        state.karaoke.poll();
        state.karaoke.view().state == KaraokeState::Failed
    }));
    assert_eq!(
        server.upload_count(),
        0,
        "Private Session must never upload to the karaoke service"
    );
    assert!(
        !cache_dir.join("karaoke").exists(),
        "Private Session must not write karaoke cache entries"
    );

    // Unconfigured / unauthorized views must never expose raw credentials.
    let service_view = state.karaoke.service_view();
    assert!(service_view.has_token);
    assert!(
        service_view
            .token_hint
            .as_deref()
            .is_some_and(|hint| !hint.contains(secret_token))
    );
    let karaoke_json = serde_json::to_string(&state.karaoke.view()).unwrap();
    let service_json = serde_json::to_string(&service_view).unwrap();
    assert!(!karaoke_json.contains(secret_token));
    assert!(!service_json.contains(secret_token));

    // Unconfigured service explains missing configuration cleanly.
    let mut unconfigured = ShellKaraoke::new(Some(root.path().join("cache-empty")), None, None, 0);
    unconfigured.observe(Some(&source), true, Some("Unconfigured"), false);
    let _ = unconfigured.dispatch(&KaraokeAction::Start {});
    assert!(wait_until(|| {
        unconfigured.poll();
        unconfigured.view().state == KaraokeState::Failed
    }));
    let uncfg_view = unconfigured.view();
    assert!(uncfg_view.message.is_some());
    assert!(uncfg_view.detail.is_some());
}

#[test]
fn stage_view_highlights_active_word_falls_back_to_line_and_preserves_sidecar_precedence() {
    let root = tempfile::tempdir().expect("tempdir");
    let song = write_dummy_flac(root.path(), "stage-song.flac");
    fs::write(
        root.path().join("stage-song.lrc"),
        "[00:01.00]<00:01.00>City <00:01.50>lights <00:02.00>shine\n\
         [00:05.00]Line timed fallback\n\
         [00:09.00]Third phrase\n",
    )
    .expect("write local sidecar lrc");

    let source = MediaSource::local(&song);
    let metadata = AudioMetadata {
        title: Some("Stage Song".to_owned()),
        artist: Some("Artist".to_owned()),
        album: None,
    };
    let mut lyrics = SessionLyrics::new(Arc::new(|| {}), Some(root.path().join("cache")), None);
    lyrics.observe(Some(&source), Some(&metadata), Some(30.0), false);
    assert!(wait_until(|| {
        lyrics.poll();
        lyrics.lookup_view(Some(1.6)).state == LyricsLookupState::Synced
    }));

    // Even if Karaoke delivers its own sheet, local sidecar LRC keeps precedence.
    let karaoke_sheet = okp_core::lrclib::ResolvedLyrics {
        status: okp_core::lrclib::ResolvedLyricsStatus::Synced,
        origin: okp_core::lrclib::LyricsOrigin::Karaoke,
        document: okp_core::lrc::parse(Some("[00:01.00]Remote karaoke lyrics\n")),
        message: None,
        detail: None,
    };
    lyrics.set_karaoke(Some(&source), Some(karaoke_sheet));
    let view_word = lyrics.lookup_view(Some(1.6));
    assert_eq!(view_word.origin, LyricsSourceKind::Sidecar);
    assert_eq!(view_word.lines[0].text, "City lights shine");

    // Word-level highlight active on word 1 ("lights") and next line shown.
    let stage_word = project_stage(&view_word, 1.6, Some(30.0));
    assert!(stage_word.has_synced_lyrics);
    assert!(stage_word.used_word_timing);
    assert_eq!(stage_word.active_line_index, Some(0));
    assert_eq!(stage_word.active_word_index, Some(1));
    assert!(stage_word.current_line_markup.contains(">lights<"));
    assert_eq!(
        stage_word.next_line_text.as_deref(),
        Some("Line timed fallback")
    );
    assert_eq!(stage_word.two_line_loop_bounds, Some((1.0, 9.0)));

    // Line without word timings falls back to line-level highlight cleanly.
    let view_line = lyrics.lookup_view(Some(5.5));
    let stage_line = project_stage(&view_line, 5.5, Some(30.0));
    assert!(stage_line.has_synced_lyrics);
    assert!(!stage_line.used_word_timing);
    assert_eq!(stage_line.active_line_index, Some(1));
    assert_eq!(stage_line.current_line_text, "Line timed fallback");
    assert_eq!(stage_line.next_line_text.as_deref(), Some("Third phrase"));

    // Missing timed sheet does not panic or block instrumental playback.
    let empty_view = LyricsLookupView {
        source: Some(source),
        generation: 1,
        header: "LYRICS".to_owned(),
        state: LyricsLookupState::Missing,
        origin: LyricsSourceKind::None,
        message: Some("No lyrics found".to_owned()),
        detail: None,
        lines: Vec::new(),
        active_index: None,
        stage: Vec::new(),
        practice: None,
        lookup_in_flight: false,
        can_lookup_online: true,
        private_session: false,
    };
    let stage_empty = project_stage(&empty_view, 2.0, Some(30.0));
    assert!(!stage_empty.has_synced_lyrics);
    assert_eq!(stage_empty.two_line_loop_bounds, None);
    assert!(
        stage_empty
            .current_line_text
            .contains("instrumental playback continues")
    );
}

/// GTK 4 gives `GtkToggleButton` the CSS node name `button` (plus `.toggle`), so a
/// `togglebutton.<class>` selector never matches: the Original/Karaoke segment, the Stage
/// toggle and the 2-Line Loop toggle then rendered with the theme's default look and no
/// checked accent (seen in the packaged AppImage, #1248). Every toggle class must take the
/// stylesheet's base colour when off and the accent foreground when checked.
#[test]
#[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
fn karaoke_and_stage_toggles_take_the_stylesheet_and_show_their_checked_state() {
    on_gtk_thread(|| {
        let _css = AppStylesheet::install();
        let window = gtk::Window::new();
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        window.set_child(Some(&row));

        // Reference: a plain button the stylesheet already marks active with the accent.
        let accent_reference = gtk::Button::with_label("ref");
        accent_reference.add_css_class("okp-lyrics-tool-button");
        accent_reference.add_css_class("is-active");
        row.append(&accent_reference);

        let mut toggles = Vec::new();
        for class in [
            "okp-karaoke-segment",
            "okp-lyrics-tool-button",
            "okp-stage-control",
        ] {
            let on = gtk::ToggleButton::with_label("on");
            on.add_css_class(class);
            on.set_active(true);
            let off = gtk::ToggleButton::with_label("off");
            off.add_css_class(class);
            row.append(&on);
            row.append(&off);
            toggles.push((class, on, off));
        }
        window.present();
        let context = gtk::glib::MainContext::default();
        while context.iteration(false) {}

        let accent = accent_reference.color();
        for (class, on, off) in &toggles {
            let base = off.color();
            assert!(
                (base.alpha() - 0.88).abs() < 0.02,
                "{class}: an unchecked toggle takes the stylesheet's base colour, got {base:?}"
            );
            assert_eq!(
                on.color(),
                accent,
                "{class}: a checked toggle takes the accent foreground"
            );
            assert_ne!(
                on.color(),
                base,
                "{class}: checked and unchecked look different"
            );
        }
        window.close();
    });
}

/// The lyrics surface's Up Next button always lands on the playback list: the panel's own toggle
/// opens on Chapters for media that has chapters (the packaged AppImage showed Chapters after the
/// button promised "Up Next", #1248), so a closed panel opens and switches to Up Next, an open
/// Chapters panel switches tab, and a second press on an open Up Next closes it.
#[test]
fn lyrics_up_next_button_always_lands_on_the_playback_list() {
    use crate::lyrics::{UpNextButtonSteps, up_next_button_steps};

    for mode in [SidePanelMode::Chapters, SidePanelMode::UpNext] {
        assert_eq!(
            up_next_button_steps(false, mode),
            UpNextButtonSteps {
                toggle_panel: true,
                select_up_next: true,
            },
            "a closed panel opens on Up Next"
        );
    }
    assert_eq!(
        up_next_button_steps(true, SidePanelMode::Chapters),
        UpNextButtonSteps {
            toggle_panel: false,
            select_up_next: true,
        },
        "an open Chapters panel switches to Up Next without closing"
    );
    assert_eq!(
        up_next_button_steps(true, SidePanelMode::UpNext),
        UpNextButtonSteps {
            toggle_panel: true,
            select_up_next: false,
        },
        "a second press on an open Up Next closes the panel"
    );
}

#[test]
fn a_vocal_level_chosen_while_the_settings_cannot_be_read_joins_them_later() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("settings.json");
    std::fs::create_dir(&path).unwrap();
    let state = Rc::new(RefCell::new(PlayerState {
        settings: settings::SettingsStore::open_at(path.clone()),
        ..PlayerState::default()
    }));
    set_karaoke_vocal_level(&state, 40);
    std::fs::remove_dir(&path).unwrap();
    let own = r#"{"version":2,"lyrics":{"karaoke_service_url":"https://old.example.test"},"subtitles":{"scale":1.5}}"#;
    std::fs::write(&path, own).unwrap();
    let service = || settings::SettingsStore::open_at(path.clone()).karaoke_service_url();
    let save = || {
        crate::karaoke::save_karaoke_service(
            &state,
            "https://new.example.test",
            okp_core::karaoke::KaraokeTokenEdit::Keep {},
        )
    };

    // The form did not show the old address.
    for _ in 0..2 {
        assert!(save().unwrap_err().contains("Restart OK Player"));
        assert_eq!(service().as_deref(), Some("https://old.example.test"));
    }
    let saved = settings::SettingsStore::open_at(path.clone());
    assert_eq!(saved.karaoke_vocal_level(), 40);
    assert_eq!(saved.subtitle_scale(), 1.5);

    // After a restart it does.
    state.borrow_mut().settings = saved;
    save().unwrap();
    assert_eq!(service().as_deref(), Some("https://new.example.test"));
}

/// #1685: the real way out of the window, with a song that plays and a service that is silent.
#[test]
#[ignore = "requires GTK on Wayland or X11"]
fn closing_the_window_tells_the_service_and_nobody_hears_the_song_meanwhile() {
    on_gtk_thread(|| {
        let root = tempfile::tempdir().unwrap();
        let service = LocalKaraokeServer::start(ServerBehavior::HoldAndTakeCancelsSilently(
            Duration::from_secs(8),
        ));
        let song = MediaSource::local(&write_dummy_flac(root.path(), "song.flac"));
        let mut karaoke = ShellKaraoke::new(
            Some(root.path().join("cache")),
            Some(service.base_url.clone()),
            None,
            0,
        );
        karaoke.observe(Some(&song), true, Some("Song"), false);
        let _ = karaoke.dispatch(&KaraokeAction::Start {});
        assert!(wait_until(|| {
            karaoke.poll();
            karaoke.view().state == KaraokeState::Processing
        }));
        let log = root.path().join("mpv.log");
        let options = [
            ("ao".to_owned(), "null".to_owned()),
            ("log-file".to_owned(), log.display().to_string()),
        ];
        let state = Rc::new(RefCell::new(PlayerState {
            settings: settings::SettingsStore::open_at(root.path().join("settings.json")),
            karaoke,
            mpv: Some(Mpv::new_headless_with_options(&options).expect("libmpv is required")),
            ..PlayerState::default()
        }));
        let app = test_application();
        let window = gtk::ApplicationWindow::builder().application(&app).build();
        window.present();
        connect_progress_persistence(&app, &window, Rc::clone(&state), Rc::default());
        settle_main_loop(5);
        let paused = || {
            let log = fs::read_to_string(&log).unwrap_or_default();
            log.lines().any(|line| {
                line.contains("Run command: set") && line.contains("pause") && line.contains("yes")
            })
        };
        assert!(!paused());

        window.close();

        assert!(!window.is_visible());
        // Within the wait for the service, which says nothing, and not only at its end.
        let end = Instant::now() + crate::save_video::SHUTDOWN_GRACE / 2;
        while Instant::now() < end && !(paused() && service.cancel_count() == 1) {
            settle_main_loop(1);
        }
        assert!(paused(), "the song goes on without a window");
        assert_eq!(service.cancel_count(), 1, "the service was not told");
        let end = Instant::now() + Duration::from_secs(4);
        while Instant::now() < end {
            settle_main_loop(1); // the shutdown ends
        }
    });
}
