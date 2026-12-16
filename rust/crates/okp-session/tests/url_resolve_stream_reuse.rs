//! Reopening a page reuses the stream resolved for it a moment ago instead of
//! running `yt-dlp` again. The kept stream starts at once; the check that
//! YouTube still serves it runs alongside, and a refusal (or an engine that
//! cannot play it) resolves the page afresh once. A fake `yt-dlp` logs every run and answers with stream addresses on a
//! local HTTP server that serves them, refuses them with 403, or answers late.
#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use okp_core::url_resolver::UrlResolverMode;
use okp_session::url_resolve::{ResolveCompletion, SessionUrlResolver};
use okp_test_fixtures::unique_temp_dir;

/// A local server that answers every request with `status`, which the test
/// may change between opens.
struct StreamServer {
    port: u16,
    status: Arc<AtomicU16>,
    delay_ms: Arc<AtomicU64>,
}

impl StreamServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let status = Arc::new(AtomicU16::new(206));
        let delay_ms = Arc::new(AtomicU64::new(0));
        let answer = Arc::clone(&status);
        let delay = Arc::clone(&delay_ms);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                std::thread::sleep(Duration::from_millis(delay.load(Ordering::SeqCst)));
                let code = answer.load(Ordering::SeqCst);
                let response = format!(
                    "HTTP/1.1 {code} X\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd"
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        Self {
            port,
            status,
            delay_ms,
        }
    }

    fn refuse(&self) {
        self.status.store(403, Ordering::SeqCst);
    }
}

struct Rig {
    _root: tempfile::TempDir,
    dir: PathBuf,
    resolver: SessionUrlResolver,
    server: StreamServer,
}

impl Rig {
    fn new() -> Self {
        let server = StreamServer::start();
        let root = unique_temp_dir("okp-stream-reuse");
        let dir = root.path().to_path_buf();
        let expire = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 6 * 60 * 60;
        let base = format!(
            "http://127.0.0.1:{}/videoplayback?expire={expire}",
            server.port
        );
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$(dirname \"$0\")/calls.log\"\n\
             printf '{{\"title\":\"Kept\",\"duration\":600,\"requested_formats\":[\
             {{\"url\":\"{base}&itag=399\",\"vcodec\":\"av01\",\"acodec\":\"none\"}},\
             {{\"url\":\"{base}&itag=251\",\"vcodec\":\"none\",\"acodec\":\"opus\"}}]}}\\n'\n"
        );
        let executable = dir.join("yt-dlp");
        fs::write(&executable, script).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let mut resolver = SessionUrlResolver::new(Arc::new(|| {}), Vec::new());
        resolver
            .configure(
                UrlResolverMode::Executable,
                Some(executable.to_string_lossy().into_owned()),
                Some(5_000),
            )
            .unwrap();
        resolver.configure_access(false, false);
        Self {
            _root: root,
            dir,
            resolver,
            server,
        }
    }

    fn open(&mut self, url: &str) -> ResolveCompletion {
        let executable = self.resolver.discover().expect("fake yt-dlp");
        self.resolver.start(executable, url.to_owned(), None, 1);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(done) = self.resolver.poll() {
                return done;
            }
            assert!(Instant::now() < deadline, "resolve did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn runs(&self) -> usize {
        self.calls().len()
    }

    /// What the check alongside playback reported, within a few seconds.
    fn refused(&mut self) -> Option<String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(url) = self.resolver.take_refused() {
                return Some(url);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }
}

#[test]
fn reopening_a_youtube_video_reuses_its_stream_without_running_yt_dlp() {
    let mut rig = Rig::new();
    let first = rig.open("https://www.youtube.com/watch?v=Tai4Dh1suDY");
    let stream = first.outcome.expect("first open resolves");
    assert_eq!(rig.runs(), 1);
    assert_eq!(rig.resolver.cached_streams(), 1);

    // The same video under another URL shape, as a shared link carries it.
    let url = "https://www.youtube.com/watch?v=Tai4Dh1suDY&pp=ygUFaGVsbG8%3D";
    let started = Instant::now();
    let again = rig.open(url);
    let reused = again.outcome.expect("reopen plays");
    assert_eq!(rig.runs(), 1, "no second yt-dlp run");
    assert_eq!(reused.media_url, stream.media_url);
    assert_eq!(reused.audio_url, stream.audio_url);
    assert_eq!(again.original_url, url);
    assert_eq!(reused.original_url, url);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_kept_stream_youtube_refuses_is_dropped_and_resolved_again() {
    let mut rig = Rig::new();
    let url = "https://youtu.be/Tai4Dh1suDY";
    rig.open(url).outcome.expect("first open resolves");
    assert_eq!(rig.refused(), None, "served: nothing to redo");
    rig.server.refuse();

    // The kept stream is handed out at once; the check alongside finds it refused.
    rig.open(url).outcome.expect("the kept stream starts");
    assert_eq!(rig.runs(), 1);
    assert_eq!(rig.refused().as_deref(), Some(url));
    assert_eq!(
        rig.resolver.cached_streams(),
        0,
        "the refused stream is gone"
    );

    // The open that follows resolves afresh, from the first step.
    rig.server.status.store(206, Ordering::SeqCst);
    rig.open(url).outcome.expect("a fresh stream");
    assert_eq!(rig.runs(), 2);
    assert!(
        !rig.calls()[1].contains("--extractor-args"),
        "{:?}",
        rig.calls()
    );
}

#[test]
fn the_check_of_a_kept_stream_never_delays_its_start() {
    let mut rig = Rig::new();
    let url = "https://youtu.be/Tai4Dh1suDY";
    rig.open(url).outcome.expect("resolves");
    rig.server.delay_ms.store(3_000, Ordering::SeqCst);
    let started = Instant::now();
    rig.open(url).outcome.expect("the kept stream starts");
    assert!(
        started.elapsed() < Duration::from_millis(2_500),
        "the kept stream came back before its check answered: {:?}",
        started.elapsed()
    );
}

#[test]
fn an_engine_failure_on_a_kept_stream_resolves_the_page_afresh_once() {
    let mut rig = Rig::new();
    let url = "https://youtu.be/Tai4Dh1suDY";
    rig.open(url).outcome.expect("resolves");
    rig.open(url).outcome.expect("reopen from the kept stream");
    assert_eq!(rig.runs(), 1);

    // The engine could not play the kept stream: the page resolves afresh.
    assert!(rig.resolver.retry_after_engine_failure(url));
    rig.open(url).outcome.expect("fresh stream");
    assert_eq!(rig.runs(), 2);
    assert!(
        !rig.resolver.retry_after_engine_failure(url),
        "a fresh stream is not retried this way"
    );
    assert!(
        !rig.resolver
            .retry_after_engine_failure("https://youtu.be/aaaaaaaaaaa"),
        "another page is not this open's"
    );
}

#[test]
fn a_private_session_neither_keeps_nor_reuses_streams() {
    let mut rig = Rig::new();
    rig.resolver.set_private(true);
    rig.open("https://youtu.be/Tai4Dh1suDY")
        .outcome
        .expect("resolves");
    rig.open("https://youtu.be/Tai4Dh1suDY")
        .outcome
        .expect("resolves");
    assert_eq!(rig.runs(), 2);
    assert_eq!(rig.resolver.cached_streams(), 0);
}

#[test]
fn a_fresh_stream_the_engine_is_refused_is_dropped_and_resolved_again_once_from_the_next_step() {
    let mut rig = Rig::new();
    let url = "https://youtu.be/Tai4Dh1suDY";
    rig.open(url).outcome.expect("a fresh stream");
    assert_eq!(rig.runs(), 1);
    assert_eq!(rig.resolver.cached_streams(), 1);
    assert!(
        !rig.resolver.retry_after_engine_failure(url),
        "a plain engine failure of a fresh stream is final"
    );

    // The host refused the media or audio URL when the engine opened it (#1273).
    assert!(rig.resolver.retry_after_engine_refusal(url));
    assert_eq!(
        rig.resolver.cached_streams(),
        0,
        "the refused stream left the cache"
    );
    rig.open(url).outcome.expect("resolved again");
    assert_eq!(rig.runs(), 2, "a fresh yt-dlp run, not the refused stream");
    assert!(
        rig.calls()[1].contains("--extractor-args"),
        "the retry starts at the next step: {:?}",
        rig.calls()
    );

    // At most one re-resolve per refusal: a refusal of the retried stream is final.
    assert!(!rig.resolver.retry_after_engine_refusal(url));
    assert!(
        !rig.resolver
            .retry_after_engine_refusal("https://youtu.be/aaaaaaaaaaa"),
        "another page is not this open's"
    );
}

#[test]
fn a_kept_stream_the_engine_is_refused_resolves_afresh_once_per_open() {
    let mut rig = Rig::new();
    let url = "https://youtu.be/Tai4Dh1suDY";
    rig.open(url).outcome.expect("resolves");
    rig.open(url).outcome.expect("reopen from the kept stream");
    assert_eq!(rig.runs(), 1);

    // The kept stream was refused: drop it and resolve from the first step.
    assert!(rig.resolver.retry_after_engine_refusal(url));
    assert_eq!(rig.resolver.cached_streams(), 0);
    rig.open(url).outcome.expect("fresh stream");
    assert_eq!(rig.runs(), 2);
    assert!(!rig.calls()[1].contains("--extractor-args"));

    // That fresh stream refused too: the open's one re-resolve is spent.
    assert!(!rig.resolver.retry_after_engine_refusal(url));
    assert!(!rig.resolver.retry_after_engine_failure(url));
    assert_eq!(rig.runs(), 2, "no loop of re-resolves");
}

#[test]
fn a_refusal_retry_does_not_outlive_another_open() {
    let mut rig = Rig::new();
    let url = "https://youtu.be/Tai4Dh1suDY";
    rig.open(url).outcome.expect("resolves");
    assert!(rig.resolver.retry_after_engine_refusal(url));
    rig.open(url).outcome.expect("resolved again");
    assert!(!rig.resolver.retry_after_engine_refusal(url));

    // A new open by the user gets its own retry again.
    rig.open("https://youtu.be/aaaaaaaaaaa")
        .outcome
        .expect("other page");
    rig.resolver.cancel();
    rig.open(url).outcome.expect("reopened");
    assert!(rig.resolver.retry_after_engine_refusal(url));
}
