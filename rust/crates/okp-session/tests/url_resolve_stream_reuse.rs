//! Reopening a page reuses the stream resolved for it a moment ago instead of
//! running `yt-dlp` again, as long as YouTube still serves it. A fake `yt-dlp`
//! logs every run and answers with stream addresses on a local HTTP server
//! that either serves them or refuses them with 403.
#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use okp_core::url_resolver::UrlResolverMode;
use okp_session::url_resolve::{ResolveCompletion, SessionUrlResolver};
use okp_test_fixtures::unique_temp_dir;

/// A local server that answers every request with `status`, which the test
/// may change between opens.
struct StreamServer {
    port: u16,
    status: Arc<AtomicU16>,
}

impl StreamServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let status = Arc::new(AtomicU16::new(206));
        let answer = Arc::clone(&status);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let code = answer.load(Ordering::SeqCst);
                let response = format!(
                    "HTTP/1.1 {code} X\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd"
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        Self { port, status }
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

    fn runs(&self) -> usize {
        fs::read_to_string(self.dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .count()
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
    rig.open("https://youtu.be/Tai4Dh1suDY")
        .outcome
        .expect("first open resolves");
    rig.server.refuse();
    // The fresh resolve's stream is refused as well; that is the chain's
    // business (it reports the bot wall), what matters is that it ran.
    let _ = rig.open("https://youtu.be/Tai4Dh1suDY").outcome;
    assert!(
        rig.runs() > 1,
        "the refused stream sent the open back to yt-dlp"
    );
    assert_eq!(
        rig.resolver.cached_streams(),
        0,
        "the refused stream is gone"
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
