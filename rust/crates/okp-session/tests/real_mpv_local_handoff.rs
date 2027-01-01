//! Cached playback hand-off over the real libmpv engine. The fake `yt-dlp` here is a
//! shell script.
#![cfg(unix)]

use okp_test_fixtures::write_executable;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use okp_core::app::{AppIdentity, Platform};
use okp_core::managed_tools::{ManagedTool, ToolSpec};
use okp_session::SCHEMA_VERSION;
use okp_session::Session;
use okp_session::protocol::{
    AudioSettingsAction, Command, DispatchResult, Event, HistoryAction, MediaSource, MpvOption,
    PlaylistAction, Query, QueryResult, ReplayCacheAction, ReplayCacheSourceState,
    ReplayCacheStatusKind, ReplayCacheView, SaveVideoAction, SaveVideoActionResult,
    SeekDetailsAction, SeekMode, SeekPrecision, SessionConfig, SessionSnapshot, SourceKind, Status,
    TrackKind, UrlResolverMode, WebCookie, YoutubeAccessAction, YoutubeAccessEvent,
};

const TEST_SPEED: f64 = 1.5;

fn engine_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "okp-real-handoff-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct MediaFixtures {
    _dir: TestDir,
    vod_1080p: PathBuf,
    vod_360p: PathBuf,
    truncated_no_moov: PathBuf,
    srt_path: PathBuf,
}

fn fixtures() -> &'static MediaFixtures {
    static FIXTURES: OnceLock<MediaFixtures> = OnceLock::new();
    FIXTURES.get_or_init(|| {
        let dir = TestDir::new("fixtures");
        let meta_path = dir.path().join("chapters.ffmeta");
        fs::write(
            &meta_path,
            ";FFMETADATA1\n\
             [CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=10000\ntitle=Opening\n\
             [CHAPTER]\nTIMEBASE=1/1000\nSTART=10000\nEND=30000\ntitle=Main Chapter\n",
        )
        .expect("write chapter ffmetadata");

        let vod_1080p = dir.path().join("vod_1080p.mp4");
        run_ffmpeg(&[
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1920x1080:rate=24:duration=30",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=30",
            "-i",
            &meta_path.to_string_lossy(),
            "-map_metadata",
            "2",
            "-map_chapters",
            "2",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-b:v",
            "1200k",
            "-maxrate",
            "1500k",
            "-bufsize",
            "3000k",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "24",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            "-movflags",
            "+faststart",
            &vod_1080p.to_string_lossy(),
        ]);

        let vod_360p = dir.path().join("vod_360p.mp4");
        run_ffmpeg(&[
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "smptebars=size=640x360:rate=24:duration=30",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=660:sample_rate=48000:duration=30",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "34",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "24",
            "-c:a",
            "aac",
            "-b:a",
            "64k",
            "-movflags",
            "+faststart",
            &vod_360p.to_string_lossy(),
        ]);

        let raw_non_faststart = dir.path().join("raw_non_faststart.mp4");
        run_ffmpeg(&[
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=320x240:r=24:d=4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=330:sample_rate=48000:duration=4",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            &raw_non_faststart.to_string_lossy(),
        ]);
        let mut raw_bytes = fs::read(&raw_non_faststart).expect("read raw mp4");
        let moov_pos = raw_bytes
            .windows(4)
            .position(|w| w == b"moov")
            .expect("raw non-faststart mp4 has moov box")
            .saturating_sub(4);
        assert!(moov_pos > 32, "moov must sit after ftyp+mdat header");
        raw_bytes.truncate(moov_pos);
        let truncated_no_moov = dir.path().join("truncated_no_moov.mp4");
        fs::write(&truncated_no_moov, &raw_bytes).expect("write truncated mp4");
        let _ = fs::remove_file(&raw_non_faststart);

        let srt_path = dir.path().join("test_subs.srt");
        fs::write(
            &srt_path,
            "1\n00:00:00,000 --> 00:00:10,000\nFirst subtitle cue\n\n\
             2\n00:00:10,000 --> 00:00:30,000\nSecond subtitle cue\n",
        )
        .expect("write external srt");

        MediaFixtures {
            _dir: dir,
            vod_1080p,
            vod_360p,
            truncated_no_moov,
            srt_path,
        }
    })
}

fn run_ffmpeg(args: &[&str]) {
    let ffmpeg = std::env::var_os("OKP_VERIFY_FFMPEG")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| std::ffi::OsString::from("ffmpeg"));
    let output = std::process::Command::new(&ffmpeg)
        .args(args)
        .output()
        .unwrap_or_else(|err| {
            panic!(
                "ffmpeg ({}) must be installed on the test host: {err}",
                ffmpeg.to_string_lossy()
            )
        });
    assert!(
        output.status.success(),
        "ffmpeg failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[derive(Default)]
struct HttpCounters {
    requests_total: AtomicU64,
    bytes_total: AtomicU64,
    video_requests: AtomicU64,
    audio_requests: AtomicU64,
    zero_range_requests: AtomicU64,
}

impl HttpCounters {
    fn snapshot(&self) -> (u64, u64) {
        (
            self.requests_total.load(Ordering::SeqCst),
            self.bytes_total.load(Ordering::SeqCst),
        )
    }
}

struct RangeHttpServer {
    addr: String,
    counters: Arc<HttpCounters>,
    refuse_403: Arc<Mutex<HashSet<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl RangeHttpServer {
    fn start(routes: HashMap<String, PathBuf>) -> Self {
        Self::start_with_refusals(routes, HashSet::new())
    }

    fn start_with_refusals(
        routes: HashMap<String, PathBuf>,
        refuse_403_paths: HashSet<String>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback HTTP server");
        listener
            .set_nonblocking(true)
            .expect("set nonblocking listener");
        let port = listener.local_addr().expect("listener addr").port();
        let addr = format!("127.0.0.1:{port}");
        let counters = Arc::new(HttpCounters::default());
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let counters_bg = Arc::clone(&counters);
        let routes = Arc::new(routes);
        let refuse_403 = Arc::new(Mutex::new(refuse_403_paths));
        let refuse_403_srv = Arc::clone(&refuse_403);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let routes = Arc::clone(&routes);
                        let refuse_403 = Arc::clone(&refuse_403);
                        let counters = Arc::clone(&counters_bg);
                        let stop_conn = Arc::clone(&stop_bg);
                        thread::spawn(move || {
                            handle_http_connection(
                                &mut stream,
                                &routes,
                                &refuse_403,
                                &counters,
                                &stop_conn,
                            );
                        });
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            counters,
            refuse_403: refuse_403_srv,
            stop,
            handle: Some(handle),
        }
    }

    fn refuse_path(&self, path: &str) {
        self.refuse_403
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(path.to_owned());
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn stats(&self) -> (u64, u64) {
        self.counters.snapshot()
    }

    fn zero_range_requests(&self) -> u64 {
        self.counters.zero_range_requests.load(Ordering::SeqCst)
    }
}

impl Drop for RangeHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_http_connection(
    stream: &mut std::net::TcpStream,
    routes: &HashMap<String, PathBuf>,
    refuse_403: &Mutex<HashSet<String>>,
    counters: &HttpCounters,
    stop: &AtomicBool,
) {
    let mut header_buf = [0u8; 8192];
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let mut total_read = 0usize;
        let header_end = loop {
            match stream.read(&mut header_buf[total_read..]) {
                Ok(0) => return,
                Ok(n) => {
                    total_read += n;
                    if let Some(pos) = header_buf[..total_read]
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                    {
                        break Some(pos + 4);
                    }
                    if total_read == header_buf.len() {
                        break None;
                    }
                }
                Err(_) => return,
            }
        };
        let Some(header_end) = header_end else {
            return;
        };
        let header_text = String::from_utf8_lossy(&header_buf[..header_end]);
        let mut lines = header_text.lines();
        let Some(request_line) = lines.next() else {
            return;
        };
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let target = parts.next().unwrap_or("/");
        let path_only = target.split('?').next().unwrap_or(target);
        let mut range_header = None;
        for line in lines {
            if let Some((name, val)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("range")
            {
                range_header = Some(val.trim().to_owned());
            }
        }

        if refuse_403
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(path_only)
        {
            counters.requests_total.fetch_add(1, Ordering::SeqCst);
            let _ = stream.write_all(
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        }
        let Some(file_path) = routes.get(path_only) else {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
            continue;
        };
        let Ok(mut file) = File::open(file_path) else {
            let _ = stream
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n");
            continue;
        };
        let total_len = file.metadata().map(|m| m.len()).unwrap_or(0);
        counters.requests_total.fetch_add(1, Ordering::SeqCst);
        if path_only.contains("audio") {
            counters.audio_requests.fetch_add(1, Ordering::SeqCst);
        } else {
            counters.video_requests.fetch_add(1, Ordering::SeqCst);
        }

        let (status_line, start, end) = if let Some(range) = range_header
            .as_deref()
            .and_then(|r| r.strip_prefix("bytes="))
            .and_then(|r| r.split_once('-'))
        {
            let start = range.0.trim().parse::<u64>().unwrap_or(0);
            let end = range
                .1
                .trim()
                .parse::<u64>()
                .ok()
                .unwrap_or_else(|| total_len.saturating_sub(1))
                .min(total_len.saturating_sub(1));
            if start >= total_len || start > end {
                let msg = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total_len}\r\nContent-Length: 0\r\n\r\n"
                );
                let _ = stream.write_all(msg.as_bytes());
                continue;
            }
            ("HTTP/1.1 206 Partial Content", start, end)
        } else {
            ("HTTP/1.1 200 OK", 0, total_len.saturating_sub(1))
        };
        if !method.eq_ignore_ascii_case("HEAD") && !path_only.ends_with(".srt") && start == 0 {
            counters.zero_range_requests.fetch_add(1, Ordering::SeqCst);
        }

        let body_len = if total_len == 0 { 0 } else { end - start + 1 };
        let content_type = if path_only.ends_with(".srt") {
            "text/plain; charset=utf-8"
        } else {
            "video/mp4"
        };
        let mut resp = format!(
            "{status_line}\r\nAccept-Ranges: bytes\r\nContent-Type: {content_type}\r\nContent-Length: {body_len}\r\n"
        );
        if status_line.contains("206") {
            resp.push_str(&format!(
                "Content-Range: bytes {start}-{end}/{total_len}\r\n"
            ));
        }
        resp.push_str("Connection: keep-alive\r\n\r\n");
        if stream.write_all(resp.as_bytes()).is_err() {
            return;
        }
        if method.eq_ignore_ascii_case("HEAD") || body_len == 0 {
            continue;
        }
        if file.seek(SeekFrom::Start(start)).is_err() {
            return;
        }
        let mut remaining = body_len;
        let mut chunk = [0u8; 32 * 1024];
        while remaining > 0 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let want = chunk.len().min(remaining as usize);
            match file.read(&mut chunk[..want]) {
                Ok(0) => break,
                Ok(n) => {
                    if stream.write_all(&chunk[..n]).is_err() {
                        return;
                    }
                    counters.bytes_total.fetch_add(n as u64, Ordering::SeqCst);
                    remaining -= n as u64;
                }
                Err(_) => return,
            }
        }
    }
}

fn session_config(root: &Path, cache_dir: PathBuf) -> SessionConfig {
    let data_dir = root.join("data");
    let config_dir = root.join("config");
    fs::create_dir_all(&data_dir).expect("create data_dir");
    fs::create_dir_all(&config_dir).expect("create config_dir");
    fs::create_dir_all(&cache_dir).expect("create cache_dir");
    SessionConfig {
        schema_version: SCHEMA_VERSION,
        app: AppIdentity {
            name: "OK Player".to_owned(),
            platform: Platform::Linux,
        },
        data_dir,
        config_dir,
        cache_dir,
        hwdec: Some("no".to_owned()),
        mpv_options: [("vo", "null"), ("ao", "null"), ("pause", "yes")]
            .into_iter()
            .map(|(name, value)| MpvOption {
                name: name.to_owned(),
                value: value.to_owned(),
            })
            .collect(),
        shell_commands: Vec::new(),
    }
}

fn configure_yt_dlp(session: &Session, script_path: &Path) {
    assert_eq!(
        session.dispatch(&Command::ConfigureUrlResolver {
            mode: UrlResolverMode::Executable,
            executable: Some(script_path.to_string_lossy().into_owned()),
            timeout_ms: None,
        }),
        DispatchResult::Applied {}
    );
}

fn open_url_cmd(url: &str) -> Command {
    Command::Open {
        source: MediaSource {
            kind: SourceKind::Url,
            location: url.to_owned(),
            path_bytes: None,
        },
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    }
}

fn unpause_when_loaded(session: &Session) -> SessionSnapshot {
    let loaded = wait_snapshot(session, Duration::from_secs(25), |s| {
        matches!(s.status, Status::Playing | Status::Paused)
    });
    assert!(
        matches!(loaded.status, Status::Playing | Status::Paused),
        "media never finished loading: {loaded:?}"
    );
    if loaded.status == Status::Paused {
        let _ = session.dispatch(&Command::SetPaused { paused: false });
    }
    wait_snapshot(session, Duration::from_secs(15), |s| {
        s.status == Status::Playing
    })
}

fn open_and_play(session: &Session, url: &str) -> SessionSnapshot {
    assert!(matches!(
        session.dispatch(&open_url_cmd(url)),
        DispatchResult::Accepted { .. }
    ));
    unpause_when_loaded(session)
}

fn replay_query(session: &Session) -> ReplayCacheView {
    match session.query(&Query::ReplayCache {}) {
        QueryResult::ReplayCache { replay_cache } => replay_cache,
        other => panic!("expected ReplayCache query result, got {other:?}"),
    }
}

fn audio_delay_query(session: &Session) -> Option<f64> {
    match session.query(&Query::AudioSettings {}) {
        QueryResult::AudioSettings { audio } => audio.delay,
        other => panic!("expected AudioSettings query result, got {other:?}"),
    }
}

fn wait_until<F>(timeout: Duration, mut predicate: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        thread::sleep(Duration::from_millis(25));
    }
    predicate()
}

fn wait_snapshot<F>(session: &Session, timeout: Duration, mut predicate: F) -> SessionSnapshot
where
    F: FnMut(&SessionSnapshot) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        let _ = session.drain_events();
        let snap = session.snapshot();
        if predicate(&snap) || Instant::now() >= deadline {
            return snap;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn has_open_fd_in(dir: &Path) -> bool {
    let canonical = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    #[cfg(target_os = "linux")]
    {
        let Ok(entries) = fs::read_dir("/proc/self/fd") else {
            return false;
        };
        for entry in entries.flatten() {
            if let Ok(target) = fs::read_link(entry.path())
                && (target.starts_with(dir) || target.starts_with(&canonical))
            {
                return true;
            }
        }
        false
    }
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{CStr, OsStr};
        use std::os::unix::ffi::OsStrExt;

        let Ok(entries) = fs::read_dir("/dev/fd") else {
            return false;
        };
        for entry in entries.flatten() {
            let Some(fd) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<libc::c_int>().ok())
            else {
                continue;
            };
            let mut buf: [libc::c_char; libc::PATH_MAX as usize] = [0; libc::PATH_MAX as usize];
            // SAFETY: F_GETPATH writes a NUL-terminated path of at most PATH_MAX bytes into buf.
            if unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) } != -1 {
                *buf.last_mut().expect("non-empty path buffer") = 0;
                // SAFETY: buf is NUL-terminated above.
                let bytes = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_bytes();
                let target = Path::new(OsStr::from_bytes(bytes));
                if target.starts_with(dir) || target.starts_with(&canonical) {
                    return true;
                }
            }
        }
        false
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = canonical;
        true
    }
}

fn json_escape_chapters_22() -> &'static str {
    r#"[{"start_time":0.0,"end_time":10.0,"title":"Opening"},{"start_time":10.0,"end_time":30.0,"title":"Main Chapter"}]"#
}

#[test]
fn youtube_1080p_at_1_5x_hands_off_seamlessly_to_disk_with_zero_network_after_and_survives_seeks_replay_and_restart()
 {
    let _guard = engine_lock();
    let fx = fixtures();
    let mut routes = HashMap::new();
    routes.insert("/1080p.mp4".to_owned(), fx.vod_1080p.clone());
    let server = RangeHttpServer::start(routes);

    let root = TestDir::new("seamless");
    let cache_dir = root.path().join("cache");
    let download_log = root.path().join("downloads.log");
    let yt_dlp_path = root.path().join("fake-yt-dlp");
    let stream_url = server.url("/1080p.mp4");

    let script = format!(
        r#"#!/usr/bin/env bash
set -eu
url="${{@: -1}}"
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  cat <<EOF
{{"id":"dQw4w9WgXcQ","title":"Local Handoff 1080p Fixture","duration":30.0,"height":1080,"vcodec":"avc1.640028","acodec":"mp4a.40.2","is_live":false,"availability":"public","url":"{stream_url}","chapters":{chapters}}}
EOF
  exit 0
fi
[[ -n "$paths" ]] || exit 1
echo "$url" >> "{log}"
sleep 0.6
out="$paths/media.mp4"
cp "{vod}" "$out"
size=$(wc -c < "$out" | tr -d '[:space:]')
printf 'OKP-PROGRESS\t%s\t%s\t%s\n' "$size" "$size" "$size"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\tdQw4w9WgXcQ\t30.0\t1080\tavc1.640028\tmp4a.40.2\t24.0\tpublic\tfalse\tnot_live\tnone\n'
"#,
        stream_url = stream_url,
        chapters = json_escape_chapters_22(),
        log = download_log.display(),
        vod = fx.vod_1080p.display(),
    );
    write_executable(&yt_dlp_path, script);

    let yt_url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
    let yt_short_url = "https://youtu.be/dQw4w9WgXcQ";

    {
        let session = Session::new(&session_config(root.path(), cache_dir.clone()))
            .expect("create real mpv session");
        configure_yt_dlp(&session, &yt_dlp_path);

        assert!(matches!(
            session.dispatch(&open_url_cmd(yt_url)),
            DispatchResult::Accepted { .. }
        ));
        let loaded = wait_snapshot(&session, Duration::from_secs(10), |s| {
            matches!(s.status, Status::Playing | Status::Paused)
                && s.video.is_some()
                && !s.tracks.is_empty()
        });
        assert!(
            matches!(loaded.status, Status::Playing | Status::Paused),
            "initial YouTube open failed to load: {loaded:?}"
        );

        let _ = session.dispatch(&Command::SetSpeed { speed: TEST_SPEED });
        let _ = session.dispatch(&Command::AddSubtitle {
            path: fx.srt_path.to_string_lossy().into_owned(),
        });
        let _ = session.dispatch(&Command::SetSubtitleDelay { seconds: 0.25 });
        let _ = session.dispatch(&Command::AudioSettings {
            action: AudioSettingsAction::SetDelay { seconds: 0.05 },
        });
        let _ = session.dispatch(&Command::SetPaused { paused: false });

        let streaming = wait_snapshot(&session, Duration::from_secs(10), |s| {
            s.status == Status::Playing
                && s.time_pos.unwrap_or(0.0) >= 0.4
                && s.video
                    .as_ref()
                    .is_some_and(|v| v.width == 1920 && v.height == 1080)
                && s.tracks
                    .iter()
                    .any(|t| t.kind == TrackKind::Subtitle && t.selected)
        });
        assert_eq!(streaming.status, Status::Playing);
        let (pre_reqs, pre_bytes) = server.stats();
        assert!(
            pre_reqs > 0 && pre_bytes > 0,
            "expected initial HTTP traffic"
        );

        assert!(
            wait_until(Duration::from_secs(26), || {
                let _ = session.drain_events();
                let view = replay_query(&session);
                view.active_source_state == ReplayCacheSourceState::PlayingCached
                    && view.status == ReplayCacheStatusKind::PlayingCached
            }),
            "timed out waiting for local handoff; replay={:?}, snap={:?}",
            replay_query(&session),
            session.snapshot()
        );

        // Allow any just-aborted TCP read thread on the previous HTTP connection to settle.
        thread::sleep(Duration::from_millis(250));
        let (reqs_at_handoff, bytes_at_handoff) = server.stats();

        let post_handoff = wait_snapshot(&session, Duration::from_secs(5), |s| {
            s.status == Status::Playing
                && s.tracks
                    .iter()
                    .any(|t| t.kind == TrackKind::Subtitle && t.selected)
                && (s.subtitle_delay - 0.25).abs() < 0.05
        });
        assert_eq!(
            post_handoff.status,
            Status::Playing,
            "playback must remain Playing through handoff"
        );
        assert!(
            post_handoff
                .speed
                .is_some_and(|sp| (sp - TEST_SPEED).abs() < 0.05),
            "expected preserved speed {TEST_SPEED}, got {:?}",
            post_handoff.speed
        );
        assert_eq!(
            post_handoff.video.as_ref().map(|v| (v.width, v.height)),
            Some((1920, 1080)),
            "expected 1080p video preserved across handoff"
        );
        assert!(
            post_handoff
                .tracks
                .iter()
                .any(|t| t.kind == TrackKind::Audio && t.selected),
            "expected active audio track after handoff"
        );
        assert!(
            post_handoff
                .tracks
                .iter()
                .any(|t| t.kind == TrackKind::Subtitle && t.selected),
            "expected external .srt track preserved after handoff"
        );
        assert!(
            (post_handoff.subtitle_delay - 0.25).abs() < 0.05,
            "expected sub_delay ~0.25, got {}",
            post_handoff.subtitle_delay
        );
        assert!(
            audio_delay_query(&session).is_some_and(|d| (d - 0.05).abs() < 0.05),
            "expected audio_delay ~0.05, got {:?}",
            audio_delay_query(&session)
        );
        assert_eq!(
            post_handoff.chapters.len(),
            2,
            "expected chapters preserved across handoff: {:?}",
            post_handoff.chapters
        );

        let files_dir = cache_dir.join("replay-cache/files");
        assert!(
            has_open_fd_in(&files_dir),
            "expected open FD in {}",
            files_dir.display()
        );

        // Play forward ~1.5s, seek back 3s, seek forward to 12s, seek to 0s and reopen short URL.
        let pos0 = post_handoff.time_pos.unwrap_or(0.0);
        let advanced = wait_snapshot(&session, Duration::from_secs(6), |s| {
            s.time_pos.unwrap_or(0.0) >= pos0 + 1.5
        });
        assert!(advanced.time_pos.unwrap_or(0.0) >= pos0 + 1.5);
        assert_eq!(server.stats(), (reqs_at_handoff, bytes_at_handoff));

        assert!(matches!(
            session.dispatch(&Command::Seek {
                seconds: -3.0,
                mode: SeekMode::Relative,
                precision: SeekPrecision::Exact,
            }),
            DispatchResult::Accepted { .. }
        ));
        thread::sleep(Duration::from_millis(800));
        assert_eq!(server.stats(), (reqs_at_handoff, bytes_at_handoff));

        assert!(matches!(
            session.dispatch(&Command::Seek {
                seconds: 12.0,
                mode: SeekMode::Absolute,
                precision: SeekPrecision::Exact,
            }),
            DispatchResult::Accepted { .. }
        ));
        let jumped = wait_snapshot(&session, Duration::from_secs(5), |s| {
            s.time_pos.unwrap_or(0.0) >= 11.5
        });
        assert!(
            jumped.time_pos.unwrap_or(0.0) >= 11.5,
            "expected forward seek to >=11.5s, got {:?}",
            jumped.time_pos
        );
        assert_eq!(server.stats(), (reqs_at_handoff, bytes_at_handoff));

        assert!(matches!(
            session.dispatch(&Command::Seek {
                seconds: 0.0,
                mode: SeekMode::Absolute,
                precision: SeekPrecision::Exact,
            }),
            DispatchResult::Accepted { .. }
        ));
        let _ = wait_snapshot(&session, Duration::from_secs(5), |s| {
            s.time_pos.unwrap_or(99.0) <= 2.0
        });
        assert_eq!(server.stats(), (reqs_at_handoff, bytes_at_handoff));

        assert!(matches!(
            session.dispatch(&open_url_cmd(yt_short_url)),
            DispatchResult::Accepted { .. }
        ));
        let reopened = wait_snapshot(&session, Duration::from_secs(8), |s| {
            matches!(s.status, Status::Playing | Status::Paused)
                && replay_query(&session).active_source_state
                    == ReplayCacheSourceState::PlayingCached
        });
        assert!(matches!(reopened.status, Status::Playing | Status::Paused));
        assert_eq!(server.stats(), (reqs_at_handoff, bytes_at_handoff));

        let dl_count = fs::read_to_string(&download_log)
            .expect("read download log")
            .lines()
            .count();
        assert_eq!(dl_count, 1, "expected exactly 1 yt-dlp download");
    }

    // Restart: new Session on same directories must replay from disk with 0 HTTP requests/bytes.
    let (reqs_before_restart, bytes_before_restart) = server.stats();
    let restarted = Session::new(&session_config(root.path(), cache_dir.clone()))
        .expect("restart session on persisted replay cache");
    configure_yt_dlp(&restarted, &yt_dlp_path);
    open_and_play(&restarted, yt_url);
    let snap = wait_snapshot(&restarted, Duration::from_secs(8), |s| {
        s.status == Status::Playing
            && s.video
                .as_ref()
                .is_some_and(|v| v.width == 1920 && v.height == 1080)
            && replay_query(&restarted).active_source_state == ReplayCacheSourceState::PlayingCached
    });
    assert_eq!(snap.status, Status::Playing);
    assert_eq!(
        replay_query(&restarted).active_source_state,
        ReplayCacheSourceState::PlayingCached
    );
    assert_eq!(server.stats(), (reqs_before_restart, bytes_before_restart));
    let dl_count_after = fs::read_to_string(&download_log)
        .expect("read download log after restart")
        .lines()
        .count();
    assert_eq!(dl_count_after, 1, "restart must not re-download");
}

/// #1880: each subtitle has its own delay, and the viewer has after the handoff what was there before it. No
/// site is asked: the video comes from a server of this test.
#[test]
fn subtitles_and_their_delays_are_after_the_handoff_as_before() {
    let _guard = engine_lock();
    let fx = fixtures();
    for case in ["added", "off", "two", "moved meanwhile"] {
        let mut routes = HashMap::new();
        routes.insert("/1080p.mp4".to_owned(), fx.vod_1080p.clone());
        let server = RangeHttpServer::start(routes);
        let root = TestDir::new("delays");
        let gate = root.path().join("gate");
        let yt_dlp_path = root.path().join("fake-yt-dlp");
        let script = format!(
            r#"#!/usr/bin/env bash
set -eu
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  cat <<EOF
{{"id":"dQw4w9WgXcQ","title":"Local Handoff 1080p Fixture","duration":30.0,"height":1080,"vcodec":"avc1.640028","acodec":"mp4a.40.2","is_live":false,"availability":"public","url":"{stream_url}","chapters":{chapters}}}
EOF
  exit 0
fi
[[ -n "$paths" ]] || exit 1
while [[ ! -e "{gate}" ]]; do sleep 0.05; done
out="$paths/media.mp4"
cp "{vod}" "$out"
size=$(wc -c < "$out" | tr -d '[:space:]')
printf 'OKP-PROGRESS\t%s\t%s\t%s\n' "$size" "$size" "$size"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\tdQw4w9WgXcQ\t30.0\t1080\tavc1.640028\tmp4a.40.2\t24.0\tpublic\tfalse\tnot_live\tnone\n'
"#,
            stream_url = server.url("/1080p.mp4"),
            chapters = json_escape_chapters_22(),
            gate = gate.display(),
            vod = fx.vod_1080p.display(),
        );
        write_executable(&yt_dlp_path, script);
        let session = Session::new(&session_config(root.path(), root.path().join("cache")))
            .expect("create real mpv session");
        configure_yt_dlp(&session, &yt_dlp_path);
        let _ = open_and_play(&session, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");

        let on = |snapshot: &SessionSnapshot| {
            let mut tracks = snapshot.tracks.iter();
            let on = tracks.find(|it| it.kind == TrackKind::Subtitle && it.selected);
            on.map(|it| it.title.clone().unwrap_or_default())
        };
        // A file by its name: the numbers of the tracks are new ones after the handoff.
        let has = |what: &str, file: Option<&str>, delay: f64| {
            let now = wait_snapshot(&session, Duration::from_secs(8), |it| {
                on(it).as_deref() == file && (it.subtitle_delay - delay).abs() < 0.01
            });
            assert!(
                on(&now).as_deref() == file && (now.subtitle_delay - delay).abs() < 0.01,
                "{case}, {what}: subtitle {:?} with {}, not {file:?} with {delay}",
                on(&now),
                now.subtitle_delay
            );
        };
        let moves = |seconds| {
            let _ = session.dispatch(&Command::SetSubtitleDelay { seconds });
        };
        let picks = |file: Option<&str>| {
            let tracks = session.snapshot().tracks;
            let id = file.map(|file| {
                let mut tracks = tracks.iter();
                let track = tracks.find(|it| it.title.as_deref() == Some(file));
                track
                    .unwrap_or_else(|| panic!("{case}: no {file} in {tracks:?}"))
                    .id
            });
            let _ = session.dispatch(&Command::SelectTrack {
                kind: TrackKind::Subtitle,
                id,
            });
        };
        let adds = |path: &Path| {
            let before = on(&session.snapshot());
            let _ = session.dispatch(&Command::AddSubtitle {
                path: path.to_string_lossy().into_owned(),
            });
            let now = wait_snapshot(&session, Duration::from_secs(8), |it| {
                on(it).is_some() && on(it) != before
            });
            assert_ne!(on(&now), before, "{case}: the added file is on");
        };
        let other = root.path().join("other.srt");
        fs::write(&other, "1\n00:00:00,000 --> 00:00:30,000\nAnother text\n").unwrap();
        let (first, second) = (Some("test_subs.srt"), Some("other.srt"));
        adds(&fx.srt_path);
        moves(0.25);
        let mut expected = (first, 0.25);
        match case {
            "off" => {
                picks(None);
                expected = (None, 0.0);
            }
            "two" => {
                adds(&other);
                has("the second has its own", second, 0.0);
                moves(-0.5);
                expected = (second, -0.5);
            }
            _ => {}
        }
        has("before", expected.0, expected.1);

        fs::write(&gate, b"go").expect("release the download");
        let is_cached = || {
            let _ = session.drain_events();
            replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
        };
        // A move while the copy is being prepared keeps the video on its stream, and one that comes while the
        // engine changes to it goes along. Whichever it is, the last delay is the one that holds.
        if case == "moved meanwhile" {
            for step in 1..=4 {
                thread::sleep(Duration::from_millis(150));
                expected.1 = 0.25 + f64::from(step) * 0.5;
                moves(expected.1);
            }
            let _ = wait_until(Duration::from_secs(3), is_cached);
        } else {
            assert!(
                wait_until(Duration::from_secs(30), is_cached),
                "{case}: no handoff: {:?}",
                replay_query(&session)
            );
        }
        thread::sleep(Duration::from_millis(700));
        has("after", expected.0, expected.1);
        match case {
            "off" => {
                picks(first);
                has("on again", first, 0.25);
            }
            "two" => {
                picks(first);
                has("the first again", first, 0.25);
                picks(second);
                has("the second again", second, -0.5);
            }
            _ => {}
        }
    }
}

#[test]
fn rejects_truncated_foreign_downgraded_and_corrupted_candidates_while_preserving_online_playback()
{
    let _guard = engine_lock();
    let fx = fixtures();
    let mut routes = HashMap::new();
    routes.insert("/1080p.mp4".to_owned(), fx.vod_1080p.clone());
    let server = RangeHttpServer::start(routes);
    let stream_url = server.url("/1080p.mp4");

    // 1. Missing-moov truncated MP4 rejected; online playback remains unaffected.
    {
        let root = TestDir::new("truncated");
        let yt_dlp = root.path().join("fake-yt-dlp");
        let script = format!(
            r#"#!/usr/bin/env bash
set -eu
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  echo '{{"id":"trun1111111","title":"Truncated VOD","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","availability":"public","is_live":false,"url":"{stream_url}"}}'
  exit 0
fi
out="$paths/media.mp4"
cp "{trunc}" "$out"
size=$(wc -c < "$out" | tr -d '[:space:]')
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\ttrun1111111\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
"#,
            stream_url = stream_url,
            trunc = fx.truncated_no_moov.display(),
        );
        write_executable(&yt_dlp, script);
        let session =
            Session::new(&session_config(root.path(), root.path().join("cache"))).expect("session");
        configure_yt_dlp(&session, &yt_dlp);
        open_and_play(&session, "https://www.youtube.com/watch?v=trun1111111");
        assert!(wait_until(Duration::from_secs(12), || {
            let _ = session.drain_events();
            let q = replay_query(&session);
            q.status == ReplayCacheStatusKind::Error && q.entry_count == 0
        }));
        let snap = session.snapshot();
        assert_eq!(snap.status, Status::Playing);
        assert_eq!(snap.video.as_ref().map(|v| v.height), Some(1080));
    }

    // 2. Foreign video_id mismatch rejected before download/promotion.
    {
        let root = TestDir::new("foreign");
        let marker = root.path().join("resolver_done");
        let yt_dlp = root.path().join("fake-yt-dlp");
        let script = format!(
            r#"#!/usr/bin/env bash
set -eu
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  if [[ ! -f "{marker}" ]]; then
    touch "{marker}"
    echo '{{"id":"fore1111111","title":"Target VOD","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","availability":"public","is_live":false,"url":"{stream_url}"}}'
  else
    echo '{{"id":"WRONG999999","title":"Foreign VOD","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","availability":"public","is_live":false,"url":"{stream_url}"}}'
  fi
  exit 0
fi
exit 1
"#,
            marker = marker.display(),
            stream_url = stream_url,
        );
        write_executable(&yt_dlp, script);
        let session =
            Session::new(&session_config(root.path(), root.path().join("cache"))).expect("session");
        configure_yt_dlp(&session, &yt_dlp);
        open_and_play(&session, "https://www.youtube.com/watch?v=fore1111111");
        assert!(wait_until(Duration::from_secs(12), || {
            let _ = session.drain_events();
            let q = replay_query(&session);
            q.status == ReplayCacheStatusKind::Error && q.entry_count == 0
        }));
        assert_ne!(
            replay_query(&session).active_source_state,
            ReplayCacheSourceState::PlayingCached
        );
        assert_eq!(session.snapshot().status, Status::Playing);
    }

    // 3. 360p candidate rejected for mid-session handoff while playing 1080p online.
    {
        let root = TestDir::new("downgrade");
        let marker = root.path().join("resolver_done");
        let dl_done = root.path().join("dl_done");
        let yt_dlp = root.path().join("fake-yt-dlp");
        let script = format!(
            r#"#!/usr/bin/env bash
set -eu
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  if [[ ! -f "{marker}" ]]; then
    touch "{marker}"
    echo '{{"id":"down1111111","title":"1080p Stream","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","availability":"public","is_live":false,"url":"{stream_url}"}}'
  else
    echo '{{"id":"down1111111","title":"360p Candidate","duration":30.0,"height":360,"vcodec":"avc1","acodec":"mp4a","availability":"public","is_live":false,"url":"{stream_url}"}}'
  fi
  exit 0
fi
out="$paths/media.mp4"
cp "{vod360}" "$out"
touch "{dl_done}"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\tdown1111111\t30.0\t360\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
"#,
            marker = marker.display(),
            dl_done = dl_done.display(),
            stream_url = stream_url,
            vod360 = fx.vod_360p.display(),
        );
        write_executable(&yt_dlp, script);
        let session =
            Session::new(&session_config(root.path(), root.path().join("cache"))).expect("session");
        configure_yt_dlp(&session, &yt_dlp);
        open_and_play(&session, "https://www.youtube.com/watch?v=down1111111");
        assert!(
            wait_until(Duration::from_secs(25), || {
                let _ = session.drain_events();
                let q = replay_query(&session);
                dl_done.exists() && !q.downloading && q.entry_count == 0
            }),
            "expected 360p candidate to download and be quarantined for QualityDowngrade: dl_done={}, replay={:?}, snap={:?}",
            dl_done.exists(),
            replay_query(&session),
            session.snapshot()
        );
        // Advance past startup settling to confirm handoff does NOT switch to the 360p file.
        let snap = wait_snapshot(&session, Duration::from_secs(4), |s| {
            s.time_pos.unwrap_or(0.0) >= 2.2
        });
        assert!(snap.time_pos.unwrap_or(0.0) >= 2.0);
        assert_ne!(
            replay_query(&session).active_source_state,
            ReplayCacheSourceState::PlayingCached
        );
        assert_eq!(snap.video.as_ref().map(|v| v.height), Some(1080));
        assert_eq!(snap.status, Status::Playing);
    }

    // 4. Tampered disk file preserving byte_len and mtime is rejected on restart via content_fingerprint.
    {
        let root = TestDir::new("tampered");
        let cache_dir = root.path().join("cache");
        let yt_dlp = root.path().join("fake-yt-dlp");
        let script = format!(
            r#"#!/usr/bin/env bash
set -eu
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  echo '{{"id":"tamp1111111","title":"Tamper Fixture","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","availability":"public","is_live":false,"url":"{stream_url}"}}'
  exit 0
fi
out="$paths/media.mp4"
cp "{vod}" "$out"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\ttamp1111111\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
"#,
            stream_url = stream_url,
            vod = fx.vod_1080p.display(),
        );
        write_executable(&yt_dlp, script);

        {
            let session =
                Session::new(&session_config(root.path(), cache_dir.clone())).expect("session");
            configure_yt_dlp(&session, &yt_dlp);
            open_and_play(&session, "https://www.youtube.com/watch?v=tamp1111111");
            assert!(wait_until(Duration::from_secs(30), || {
                let _ = session.drain_events();
                replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
            }));
        }

        let files_dir = cache_dir.join("replay-cache/files");
        let cached_file = fs::read_dir(&files_dir)
            .expect("read cached files dir")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.is_file())
            .expect("expected committed replay file");
        let orig_mtime = fs::metadata(&cached_file)
            .expect("orig metadata")
            .modified()
            .expect("orig mtime");
        let orig_len = fs::metadata(&cached_file).unwrap().len();
        {
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&cached_file)
                .expect("open cached file for tampering");
            let offset = (orig_len / 2).max(64);
            let mut byte = [0u8; 1];
            file.seek(SeekFrom::Start(offset)).unwrap();
            file.read_exact(&mut byte).unwrap();
            byte[0] ^= 0xFF;
            file.seek(SeekFrom::Start(offset)).unwrap();
            file.write_all(&byte).unwrap();
            file.flush().unwrap();
            file.set_modified(orig_mtime).expect("restore mtime");
        }
        assert_eq!(fs::metadata(&cached_file).unwrap().len(), orig_len);
        assert_eq!(
            fs::metadata(&cached_file).unwrap().modified().unwrap(),
            orig_mtime
        );

        let (reqs_before, _) = server.stats();
        let session =
            Session::new(&session_config(root.path(), cache_dir.clone())).expect("restart");
        configure_yt_dlp(&session, &yt_dlp);
        open_and_play(&session, "https://www.youtube.com/watch?v=tamp1111111");
        let snap = wait_snapshot(&session, Duration::from_secs(10), |s| {
            s.status == Status::Playing && s.time_pos.unwrap_or(0.0) >= 0.3
        });
        assert_eq!(snap.status, Status::Playing);
        assert!(
            server.stats().0 > reqs_before,
            "tampered entry must be rejected and streamed online instead"
        );
        assert!(
            !cached_file.exists(),
            "tampered cache file must be invalidated and removed from disk"
        );
    }
}

#[test]
fn download_yields_to_seek_resumes_partial_staging_and_recovers_from_failure() {
    let _guard = engine_lock();
    let fx = fixtures();
    let mut routes = HashMap::new();
    routes.insert("/1080p.mp4".to_owned(), fx.vod_1080p.clone());
    let server = RangeHttpServer::start(routes);
    let stream_url = server.url("/1080p.mp4");

    // 1. Seek triggers immediate yield preserving `.part`, followed by `--continue` resume -> handoff.
    {
        let root = TestDir::new("yield_resume");
        let cache_dir = root.path().join("cache");
        let part_ready = root.path().join("part_ready");
        let log = root.path().join("transfer.log");
        let yt_dlp = root.path().join("fake-yt-dlp");
        let full_bytes = fs::metadata(&fx.vod_1080p).unwrap().len();
        let split_bytes = full_bytes / 2;

        let script = format!(
            r#"#!/usr/bin/env bash
set -eu
is_dump=0
has_continue=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--continue" ]]; then has_continue=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  echo '{{"id":"yiel1111111","title":"Yield Fixture","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","availability":"public","is_live":false,"url":"{stream_url}"}}'
  exit 0
fi
[[ -n "$paths" ]] || exit 1
part="$paths/media.mp4.part"
out="$paths/media.mp4"
if [[ ! -f "$part" ]]; then
  head -c {split} "{vod}" > "$part"
  echo "attempt1-part:{split}" >> "{log}"
  touch "{part_ready}"
  exec sleep 30
fi
existing=$(wc -c < "$part" | tr -d '[:space:]')
echo "resumed:continue=$has_continue:existing=$existing" >> "{log}"
tail -c +$((existing + 1)) "{vod}" >> "$part"
mv "$part" "$out"
size=$(wc -c < "$out" | tr -d '[:space:]')
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\tyiel1111111\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
"#,
            stream_url = stream_url,
            split = split_bytes,
            vod = fx.vod_1080p.display(),
            log = log.display(),
            part_ready = part_ready.display(),
        );
        write_executable(&yt_dlp, script);

        let session =
            Session::new(&session_config(root.path(), cache_dir.clone())).expect("create session");
        configure_yt_dlp(&session, &yt_dlp);
        open_and_play(&session, "https://www.youtube.com/watch?v=yiel1111111");

        assert!(
            wait_until(Duration::from_secs(12), || {
                let _ = session.drain_events();
                let _ = replay_query(&session);
                part_ready.exists()
            }),
            "timed out waiting for attempt 1 .part write"
        );

        assert!(matches!(
            session.dispatch(&Command::Seek {
                seconds: 3.0,
                mode: SeekMode::Absolute,
                precision: SeekPrecision::Exact,
            }),
            DispatchResult::Accepted { .. }
        ));

        assert!(
            wait_until(Duration::from_secs(5), || {
                let _ = session.drain_events();
                let q = replay_query(&session);
                !q.downloading && q.status == ReplayCacheStatusKind::Idle && q.staged_bytes > 0
            }),
            "expected yielded state preserving .part staging: {:?}",
            replay_query(&session)
        );
        assert!(
            replay_query(&session).staged_bytes >= split_bytes,
            "partial .part bytes must remain staged after yield"
        );

        // Wait past yield_cooldown (4s) + seek_quiet_for_start (4s) for automatic resume -> handoff.
        assert!(
            wait_until(Duration::from_secs(26), || {
                let _ = session.drain_events();
                let q = replay_query(&session);
                q.active_source_state == ReplayCacheSourceState::PlayingCached
            }),
            "expected partial download to resume and complete handoff; replay={:?}, log={:?}",
            replay_query(&session),
            fs::read_to_string(&log)
        );

        let log_text = fs::read_to_string(&log).expect("read log");
        assert!(log_text.contains(&format!("resumed:continue=1:existing={split_bytes}")));
        assert_eq!(replay_query(&session).staged_bytes, 0);
    }

    // 2. Bounded transient retry failures eventually stop cleanly and clean up staging.
    {
        let root = TestDir::new("bounded_retry");
        let log = root.path().join("fail.log");
        let yt_dlp = root.path().join("fake-yt-dlp");
        let script = format!(
            r#"#!/usr/bin/env bash
set -eu
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  echo '{{"id":"fail1111111","title":"Fail Fixture","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","availability":"public","is_live":false,"url":"{stream_url}"}}'
  exit 0
fi
head -c 4096 /dev/zero > "$paths/media.mp4.part"
echo "failed-attempt" >> "{log}"
exit 1
"#,
            stream_url = stream_url,
            log = log.display(),
        );
        write_executable(&yt_dlp, script);

        let session = Session::new(&session_config(root.path(), root.path().join("cache")))
            .expect("create session");
        configure_yt_dlp(&session, &yt_dlp);
        open_and_play(&session, "https://www.youtube.com/watch?v=fail1111111");

        assert!(
            wait_until(Duration::from_secs(26), || {
                let _ = session.drain_events();
                let q = replay_query(&session);
                q.status == ReplayCacheStatusKind::Error && !q.downloading && q.staged_bytes == 0
            }),
            "expected bounded retry abandonment + staging cleanup; view={:?}, log={:?}",
            replay_query(&session),
            fs::read_to_string(&log)
        );
        let attempts = fs::read_to_string(&log).unwrap_or_default().lines().count();
        assert_eq!(
            attempts, 3,
            "expected 1 initial attempt + 2 bounded retries"
        );
        assert_eq!(replay_query(&session).staged_bytes, 0);
        assert_eq!(session.snapshot().status, Status::Playing);
    }
}

#[test]
fn enforces_privacy_account_live_profile_isolation_limits_and_cleanup() {
    let _guard = engine_lock();
    let first_url = "https://www.youtube.com/watch?v=polc1111111";
    let second_url = "https://www.youtube.com/watch?v=polc2222222";
    let live_url = "https://www.youtube.com/watch?v=live1111111";
    let slow_url = "https://www.youtube.com/watch?v=slow1111111";
    let account_url = "https://www.youtube.com/watch?v=acct1111111";
    for url in [first_url, second_url, live_url, slow_url, account_url] {
        okp_core::youtube_captions::remember_for_tests(url, &[]);
    }
    let fx = fixtures();
    let mut routes = HashMap::new();
    routes.insert("/1080p.mp4".to_owned(), fx.vod_1080p.clone());
    let server = RangeHttpServer::start(routes);
    let stream_url = server.url("/1080p.mp4");

    // 1. Private mode, Live stream, CancelDownload, SetLimit & Clear with active pin.
    {
        let root = TestDir::new("policy_cleanup");
        let cache_dir = root.path().join("cache");
        let log = root.path().join("dl.log");
        let slow_ready = root.path().join("slow_ready");
        let yt_dlp = root.path().join("fake-yt-dlp");
        let script = format!(
            r#"#!/usr/bin/env bash
set -eu
url="${{@: -1}}"
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
vid="${{url##*v=}}"
vid="${{vid%%&*}}"
if [[ "$is_dump" == "1" ]]; then
  if [[ "$url" == *"live1111111"* ]]; then
    echo "{{\"id\":\"$vid\",\"title\":\"Live Stream\",\"duration\":30.0,\"height\":1080,\"is_live\":true,\"live_status\":\"is_live\",\"url\":\"{stream_url}\"}}"
  else
    echo "{{\"id\":\"$vid\",\"title\":\"Policy Video\",\"duration\":30.0,\"height\":1080,\"vcodec\":\"avc1\",\"acodec\":\"mp4a\",\"availability\":\"public\",\"is_live\":false,\"url\":\"{stream_url}\"}}"
  fi
  exit 0
fi
echo "$url" >> "{log}"
if [[ "$url" == *"slow1111111"* ]]; then
  head -c 2048 /dev/zero > "$paths/media.mp4.part"
  touch "{slow_ready}"
  exec sleep 30
fi
out="$paths/media.mp4"
cp "{vod}" "$out"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\t%s\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n' "$vid"
"#,
            stream_url = stream_url,
            log = log.display(),
            slow_ready = slow_ready.display(),
            vod = fx.vod_1080p.display(),
        );
        write_executable(&yt_dlp, script);

        let session =
            Session::new(&session_config(root.path(), cache_dir.clone())).expect("session");
        session.disable_url_previews_for_tests();
        configure_yt_dlp(&session, &yt_dlp);

        // Private mode suppresses caching completely.
        session.dispatch(&Command::History {
            action: HistoryAction::SetPrivate { enabled: true },
        });
        open_and_play(&session, first_url);
        assert_eq!(
            replay_query(&session).active_source_state,
            ReplayCacheSourceState::ExcludedPrivate
        );
        assert_eq!(replay_query(&session).entry_count, 0);
        assert!(!log.exists());

        // Live stream is excluded cleanly.
        session.dispatch(&Command::History {
            action: HistoryAction::SetPrivate { enabled: false },
        });
        open_and_play(&session, live_url);
        assert!(wait_until(Duration::from_secs(8), || {
            let _ = session.drain_events();
            replay_query(&session).active_source_state == ReplayCacheSourceState::ExcludedIneligible
        }));
        assert_eq!(replay_query(&session).entry_count, 0);
        assert!(!log.exists());

        // CancelDownload cancels active job and cleans staging.
        open_and_play(&session, slow_url);
        assert!(wait_until(Duration::from_secs(10), || {
            let _ = replay_query(&session);
            slow_ready.exists()
        }));
        assert!(matches!(
            session.dispatch(&Command::ReplayCache {
                action: ReplayCacheAction::CancelDownload {},
            }),
            DispatchResult::Applied {}
        ));
        assert!(wait_until(Duration::from_secs(5), || {
            let q = replay_query(&session);
            !q.downloading && q.staged_bytes == 0
        }));

        // Cache entry A then entry B, verify pin protection under Clear and eviction under SetLimit.
        open_and_play(&session, first_url);
        assert!(wait_until(Duration::from_secs(15), || {
            let _ = session.drain_events();
            replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
        }));
        let view_one = replay_query(&session);
        assert_eq!(view_one.entry_count, 1);
        assert_eq!(view_one.pinned_count, 1);
        let one_size = view_one.used_bytes;

        // Cache second distinct URL (polc2222222).
        open_and_play(&session, second_url);
        assert!(wait_until(Duration::from_secs(15), || {
            let _ = session.drain_events();
            replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
                && replay_query(&session).entry_count == 2
        }));
        assert_eq!(replay_query(&session).pinned_count, 1);

        // SetLimit to fit one entry: evicts unpinned first entry while retaining pinned active one.
        assert_eq!(
            session.dispatch(&Command::ReplayCache {
                action: ReplayCacheAction::SetLimit {
                    max_bytes: one_size,
                },
            }),
            DispatchResult::Applied {}
        );
        let after_limit = replay_query(&session);
        assert_eq!(after_limit.entry_count, 1);
        assert_eq!(after_limit.pinned_count, 1);

        // Clear keeps active pinned entry protected, then Closing + Clear deletes it cleanly.
        assert_eq!(
            session.dispatch(&Command::ReplayCache {
                action: ReplayCacheAction::Clear {},
            }),
            DispatchResult::Applied {}
        );
        assert_eq!(replay_query(&session).entry_count, 1);
        let _ = session.dispatch(&Command::Close {});
        assert_eq!(
            session.dispatch(&Command::ReplayCache {
                action: ReplayCacheAction::Clear {},
            }),
            DispatchResult::Applied {}
        );
        assert_eq!(replay_query(&session).entry_count, 0);
        assert_eq!(replay_query(&session).used_bytes, 0);

        // Profile isolation: distinct cache_dir sees empty cache and streams over HTTP instead.
        let (reqs_before, _) = server.stats();
        let profile_b = TestDir::new("profile_b");
        let cfg_b = session_config(profile_b.path(), profile_b.path().join("cache_b"));
        let session_b = Session::new(&cfg_b).expect("profile b session");
        session_b.disable_url_previews_for_tests();
        configure_yt_dlp(&session_b, &yt_dlp);
        assert_eq!(replay_query(&session_b).entry_count, 0);
        open_and_play(&session_b, second_url);
        let snap_b = wait_snapshot(&session_b, Duration::from_secs(10), |s| {
            s.status == Status::Playing && s.time_pos.unwrap_or(0.0) >= 0.2
        });
        assert_eq!(snap_b.status, Status::Playing);
        assert!(server.stats().0 > reqs_before);
    }

    // 2. Signed-in connected YouTube account isolation disables background caching & handoff.
    {
        let root = TestDir::new("account_isolated");
        let cache_dir = root.path().join("cache");
        let log = root.path().join("account_dl.log");
        let data_dir = root.path().join("data");
        let checked_at = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
        let install_recently_checked_tool = |spec: ToolSpec, script: &str| {
            let tool_dir = data_dir.join("tools").join(spec.name);
            let executable = ManagedTool::in_dir(tool_dir.clone(), spec).executable_path();
            fs::create_dir_all(executable.parent().unwrap()).expect("create managed tool dir");
            write_executable(&executable, script);
            fs::write(
                tool_dir.join("state.json"),
                format!("{{\"checked_at\":{checked_at}}}"),
            )
            .expect("record recent managed tool check");
        };
        install_recently_checked_tool(ToolSpec::deno().unwrap(), "#!/usr/bin/env bash\nexit 0\n");
        let script = format!(
            r#"#!/usr/bin/env bash
set -eu
if [[ "$#" == 1 && "$1" == "--version" ]]; then exit 0; fi
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  echo '{{"id":"acct1111111","title":"Signed-In Fixture","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","availability":"public","is_live":false,"url":"{stream_url}"}}'
  exit 0
fi
echo "unexpected-download" >> "{log}"
exit 1
"#,
            stream_url = stream_url,
            log = log.display(),
        );
        install_recently_checked_tool(ToolSpec::yt_dlp().unwrap(), &script);

        let session =
            Session::new(&session_config(root.path(), cache_dir.clone())).expect("account session");
        session.disable_url_previews_for_tests();
        session.dispatch(&Command::ConfigureUrlResolver {
            mode: UrlResolverMode::System,
            executable: None,
            timeout_ms: None,
        });
        session.dispatch(&Command::YoutubeAccess {
            action: YoutubeAccessAction::Configure {
                web_view: true,
                managed_yt_dlp: true,
            },
        });
        session.dispatch(&Command::YoutubeAccess {
            action: YoutubeAccessAction::Account { connected: true },
        });
        session.dispatch(&open_url_cmd(account_url));

        let answered = wait_until(Duration::from_secs(6), || {
            let _ = session.snapshot();
            let mut got = false;
            for event in session.drain_events() {
                if let Event::YoutubeAccess {
                    event: YoutubeAccessEvent::AccountCookies { generation },
                } = event
                {
                    session.dispatch(&Command::YoutubeAccess {
                        action: YoutubeAccessAction::AccountCookies {
                            generation,
                            cookies: vec![WebCookie {
                                name: "SAPISID".to_owned(),
                                value: "fixture-token".to_owned(),
                                domain: ".youtube.com".to_owned(),
                                path: "/".to_owned(),
                                secure: true,
                                http_only: true,
                                expires: None,
                            }],
                        },
                    });
                    got = true;
                }
            }
            got
        });
        assert!(answered, "expected AccountCookies prompt");

        unpause_when_loaded(&session);
        let snap = wait_snapshot(&session, Duration::from_secs(10), |s| {
            s.status == Status::Playing && s.time_pos.unwrap_or(0.0) >= 2.0
        });
        assert_eq!(snap.status, Status::Playing);
        assert_eq!(replay_query(&session).entry_count, 0);
        assert_ne!(
            replay_query(&session).active_source_state,
            ReplayCacheSourceState::PlayingCached
        );
        assert!(
            !log.exists(),
            "signed-in account session must never download"
        );
    }
}

fn bmff_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

#[test]
fn handoff_128kib_midfile_tamper_with_preserved_mtime_is_rejected_for_handoff_and_reopen() {
    let _guard = engine_lock();
    let root = TestDir::new("tamper_128kib");
    let big_mp4 = root.path().join("big_1080p.mp4");
    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1920x1080:rate=24:duration=20",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=20",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-b:v",
        "400k",
        "-minrate",
        "400k",
        "-maxrate",
        "400k",
        "-bufsize",
        "800k",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "24",
        "-c:a",
        "aac",
        "-b:a",
        "96k",
        "-movflags",
        "+faststart",
        &big_mp4.to_string_lossy(),
    ]);
    assert!(
        fs::metadata(&big_mp4).unwrap().len() > 512 * 1024,
        "fixture MP4 must exceed 512 KiB"
    );

    let mut routes = HashMap::new();
    routes.insert("/big.mp4".to_owned(), big_mp4.clone());
    let server = RangeHttpServer::start(routes);
    let stream_url = server.url("/big.mp4");
    let cache_dir = root.path().join("cache");
    let yt_dlp = root.path().join("fake-yt-dlp");
    let yt_url = "https://www.youtube.com/watch?v=mid128kib11";

    let script = format!(
        r#"#!/usr/bin/env bash
set -eu
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  echo '{{"id":"mid128kib11","title":"Midfile Tamper Fixture","duration":20.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"url":"{stream_url}"}}'
  exit 0
fi
out="$paths/media.mp4"
cp "{vod}" "$out"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\tmid128kib11\t20.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
"#,
        stream_url = stream_url,
        vod = big_mp4.display(),
    );
    write_executable(&yt_dlp, script);

    // 1. Seed a clean cached entry and confirm real playback caches & hands off.
    {
        let session =
            Session::new(&session_config(root.path(), cache_dir.clone())).expect("seed session");
        configure_yt_dlp(&session, &yt_dlp);
        open_and_play(&session, yt_url);
        assert!(wait_until(Duration::from_secs(20), || {
            let _ = session.drain_events();
            replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
        }));
    }

    // 2. Flip 128 KiB starting at len / 4 while restoring byte length, atime, and mtime.
    let files_dir = cache_dir.join("replay-cache/files");
    let cached_file = fs::read_dir(&files_dir)
        .expect("read cached files dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.is_file())
        .expect("committed replay file present");
    let orig_meta = fs::metadata(&cached_file).expect("cached metadata");
    let orig_len = orig_meta.len();
    let orig_mtime = orig_meta.modified().expect("orig mtime");
    let orig_atime = orig_meta.accessed().expect("orig atime");
    let orig_fp = okp_core::replay_handoff::compute_content_fingerprint(&cached_file)
        .expect("compute baseline fingerprint");
    let tamper_offset = orig_len / 4;
    let tamper_len = 128 * 1024usize;
    assert!(
        tamper_offset > 64 * 1024 && tamper_offset + (tamper_len as u64) + 64 * 1024 <= orig_len
    );
    let tampered_first_byte = {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&cached_file)
            .expect("open cached file for 128 KiB tamper");
        let mut buf = vec![0u8; tamper_len];
        file.seek(SeekFrom::Start(tamper_offset)).unwrap();
        file.read_exact(&mut buf).unwrap();
        for b in &mut buf {
            *b ^= 0xA5;
        }
        let first = buf[0];
        file.seek(SeekFrom::Start(tamper_offset)).unwrap();
        file.write_all(&buf).unwrap();
        file.flush().unwrap();
        file.set_times(
            FileTimes::new()
                .set_accessed(orig_atime)
                .set_modified(orig_mtime),
        )
        .expect("restore atime and mtime");
        first
    };
    assert_eq!(fs::metadata(&cached_file).unwrap().len(), orig_len);
    assert_eq!(
        fs::metadata(&cached_file).unwrap().modified().unwrap(),
        orig_mtime
    );

    // 3. Content integrity fingerprint must detect the 128 KiB mid-file tamper despite identical size + mtime.
    let tampered_fp = okp_core::replay_handoff::compute_content_fingerprint(&cached_file)
        .expect("compute tampered fingerprint");
    assert_ne!(
        tampered_fp, orig_fp,
        "128 KiB mid-file tamper must alter full-file fingerprint"
    );

    // 4. Restarting Session must reject the tampered file via open_replay and stream online.
    let (reqs_before, _) = server.stats();
    let session = Session::new(&session_config(root.path(), cache_dir.clone())).expect("reopen");
    configure_yt_dlp(&session, &yt_dlp);
    let snap = open_and_play(&session, yt_url);
    let playing = wait_snapshot(&session, Duration::from_secs(10), |s| {
        s.status == Status::Playing && s.time_pos.unwrap_or(0.0) >= 0.3
    });
    assert_eq!(playing.status, Status::Playing);
    assert_eq!(snap.status, Status::Playing);
    assert!(
        server.stats().0 > reqs_before,
        "post-restart open_replay must reject 128 KiB midfile tamper and stream online"
    );
    assert!(wait_until(Duration::from_secs(5), || {
        fs::read(&cached_file)
            .ok()
            .and_then(|bytes| bytes.get(tamper_offset as usize).copied())
            != Some(tampered_first_byte)
    }));
}

#[test]
fn handoff_keeps_stream_recovery_budget_intact_across_post_load_rollback_and_fallback() {
    let _guard = engine_lock();
    let fx = fixtures();

    // Part A: Box-valid partial-mdat faststart MP4 (~35% of mdat) passes verify_media_container
    // and t=0 preprobe (valid ftyp + 30s 1080p moov + exact-sized mdat), commits handoff, then
    // hits premature EOF well before 25s (preserving #1333 recovery budget across fallback),
    // then the reopened stream gets HTTP 403 and #1333 single-use recovery MUST still fire.
    let root = TestDir::new("budget_preserved");
    let cache_dir = root.path().join("cache");
    let raw_1080 = fs::read(&fx.vod_1080p).expect("read vod_1080p");
    let truncated_after_head = root.path().join("trunc_after_head.mp4");
    {
        let mut pos = 0usize;
        let mut mdat_off = None;
        while pos + 8 <= raw_1080.len() {
            let sz = u32::from_be_bytes(raw_1080[pos..pos + 4].try_into().unwrap()) as usize;
            assert!(sz >= 8, "valid mp4 box header");
            if &raw_1080[pos + 4..pos + 8] == b"mdat" {
                mdat_off = Some(pos);
                break;
            }
            pos += sz;
        }
        let mdat_off = mdat_off.expect("vod_1080p top-level mdat");
        let full_payload = raw_1080.len().saturating_sub(mdat_off + 8);
        let keep_payload = (full_payload * 35) / 100;
        let mut trunc = Vec::with_capacity(mdat_off + 8 + keep_payload);
        trunc.extend_from_slice(&raw_1080[..mdat_off]);
        trunc.extend_from_slice(&((8 + keep_payload) as u32).to_be_bytes());
        trunc.extend_from_slice(b"mdat");
        trunc.extend_from_slice(&raw_1080[mdat_off + 8..mdat_off + 8 + keep_payload]);
        fs::write(&truncated_after_head, &trunc).expect("write box-valid 35%-mdat mp4");
    }

    let mut routes = HashMap::new();
    routes.insert("/flaky1080p.mp4".to_owned(), fx.vod_1080p.clone());
    routes.insert("/1080p.mp4".to_owned(), fx.vod_1080p.clone());
    routes.insert("/always403.mp4".to_owned(), fx.vod_1080p.clone());
    let mut refusals = HashSet::new();
    refusals.insert("/always403.mp4".to_owned());
    let server = RangeHttpServer::start_with_refusals(routes, refusals);

    let resolve_count_file = root.path().join("resolves.txt");
    let yt_dlp = root.path().join("fake-yt-dlp");
    let script = format!(
        r#"#!/usr/bin/env bash
set -eu
is_dump=0
is_flat=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--flat-playlist" ]]; then is_flat=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" && "$is_flat" == "0" ]]; then
  echo "resolve" >> "{resolve_log}"
  n=$(wc -l < "{resolve_log}" | tr -d ' ')
  if [[ "$n" == "1" ]]; then
    target="{flaky_url}"
  else
    target="{good_url}"
  fi
  echo '{{"id":"rbk11111111","title":"Budget Preservation Fixture","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"url":"'"$target"'"}}'
  exit 0
fi
if [[ "$is_dump" == "1" ]]; then
  echo '{{"id":"rbk11111111","title":"Budget Preservation Fixture","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"url":"{good_url}"}}'
  exit 0
fi
sleep 1.0
out="$paths/media.mp4"
cp "{trunc_vod}" "$out"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\trbk11111111\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
"#,
        resolve_log = resolve_count_file.display(),
        flaky_url = server.url("/flaky1080p.mp4"),
        good_url = server.url("/1080p.mp4"),
        trunc_vod = truncated_after_head.display(),
    );
    write_executable(&yt_dlp, script);

    let session = Session::new(&session_config(root.path(), cache_dir)).expect("session");
    configure_yt_dlp(&session, &yt_dlp);
    open_and_play(&session, "https://www.youtube.com/watch?v=rbk11111111");
    assert!(wait_until(Duration::from_secs(15), || {
        let _ = session.drain_events();
        replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
    }));
    server.refuse_path("/flaky1080p.mp4");
    let _ = session.dispatch(&Command::SetSpeed { speed: 2.5 });

    assert!(
        wait_until(Duration::from_secs(25), || {
            let _ = session.drain_events();
            let resolves = fs::read_to_string(&resolve_count_file)
                .map(|s| s.lines().count())
                .unwrap_or(0);
            resolves >= 2 && session.snapshot().status == Status::Playing
        }),
        "expected resolve 1 (play) and resolve 2 (#1333 recovery after fallback hit 403); resolves={}, snap={:?}",
        fs::read_to_string(&resolve_count_file)
            .map(|s| s.lines().count())
            .unwrap_or(0),
        session.snapshot()
    );

    // Part B: Direct corrupt cached open fallback -> 403 -> #1333 recovery also intact.
    let root_b = TestDir::new("budget_fallback");
    let cache_b = root_b.path().join("cache");
    let fallback_url = "https://www.youtube.com/watch?v=rbfb2222222";
    {
        let cache = okp_core::replay_cache::ReplayCache::open(
            cache_b.join("replay-cache"),
            16 * 1024 * 1024,
        )
        .unwrap();
        let staging = cache
            .begin_download(fallback_url, okp_core::media_download::DownloadJobId(1))
            .unwrap();
        let staged = staging
            .download_target()
            .staging_directory
            .join("media.mp4");
        fs::copy(&fx.truncated_no_moov, &staged).unwrap();
        let len = fs::metadata(&staged).unwrap().len();
        let _ = cache
            .complete_download(
                staging,
                okp_core::media_download::DownloadedMedia::new(staged, len).unwrap(),
                1,
            )
            .unwrap();
    }
    let resolve_b = root_b.path().join("resolves_b.txt");
    let yt_dlp_b = root_b.path().join("fake-yt-dlp-b");
    let script_b = format!(
        r#"#!/usr/bin/env bash
set -eu
is_dump=0
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
done
if [[ "$is_dump" == "1" ]]; then
  echo "resolve" >> "{resolve_log}"
  n=$(wc -l < "{resolve_log}" | tr -d ' ')
  if [[ "$n" == "1" ]]; then
    target="{refuse_url}"
  else
    target="{good_url}"
  fi
  echo '{{"id":"rbfb2222222","title":"Fallback 403 Recovery","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","availability":"public","is_live":false,"url":"'"$target"'"}}'
  exit 0
fi
exit 1
"#,
        resolve_log = resolve_b.display(),
        refuse_url = server.url("/always403.mp4"),
        good_url = server.url("/1080p.mp4"),
    );
    write_executable(&yt_dlp_b, script_b);
    let session_b = Session::new(&session_config(root_b.path(), cache_b)).expect("session b");
    configure_yt_dlp(&session_b, &yt_dlp_b);
    assert!(matches!(
        session_b.dispatch(&open_url_cmd(fallback_url)),
        DispatchResult::Accepted { .. }
    ));
    let _ = unpause_when_loaded(&session_b);
    assert!(
        wait_until(Duration::from_secs(20), || {
            let _ = session_b.drain_events();
            let resolves = fs::read_to_string(&resolve_b)
                .map(|s| s.lines().count())
                .unwrap_or(0);
            resolves >= 2 && session_b.snapshot().status == Status::Playing
        }),
        "expected cached fallback + #1333 recovery resolve; resolves={}",
        fs::read_to_string(&resolve_b)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    );
}

#[test]
fn handoff_failure_before_commit_keeps_active_stream_alive_and_avoids_whole_stream_rerequest() {
    let _guard = engine_lock();
    let fx = fixtures();
    let mut routes = HashMap::new();
    routes.insert("/1080p.mp4".to_owned(), fx.vod_1080p.clone());
    let server = RangeHttpServer::start(routes);

    let root = TestDir::new("preprobe_fail_keeps_stream");
    let cache_dir = root.path().join("cache");
    let bad_isobmff = root.path().join("empty_tracks_valid_boxes.mp4");
    let mut boxes = bmff_box(b"ftyp", b"isom\x00\x00\x00\x00isom");
    boxes.extend_from_slice(&bmff_box(b"moov", b"mvhd\x00\x00\x00\x00"));
    boxes.extend_from_slice(&bmff_box(b"mdat", b"unplayable-empty-moov-payload"));
    fs::write(&bad_isobmff, &boxes).expect("write valid-box unplayable mp4");

    let resolve_log = root.path().join("resolves.log");
    let yt_dlp = root.path().join("fake-yt-dlp");
    let script = format!(
        r#"#!/usr/bin/env bash
set -eu
is_dump=0
is_flat=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--flat-playlist" ]]; then is_flat=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  if [[ "$is_flat" == "0" ]]; then
    echo "resolve" >> "{resolve_log}"
  fi
  echo '{{"id":"keepalive11","title":"Keep Alive Fixture","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"url":"{stream_url}"}}'
  exit 0
fi
sleep 1.8
out="$paths/media.mp4"
cp "{bad_vod}" "$out"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\tkeepalive11\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
"#,
        resolve_log = resolve_log.display(),
        stream_url = server.url("/1080p.mp4"),
        bad_vod = bad_isobmff.display(),
    );
    write_executable(&yt_dlp, script);

    let session = Session::new(&session_config(root.path(), cache_dir)).expect("session");
    configure_yt_dlp(&session, &yt_dlp);
    open_and_play(&session, "https://www.youtube.com/watch?v=keepalive11");

    // Capture initial settled offset-0 request count before download finishes & preprobe fails.
    let steady = wait_snapshot(&session, Duration::from_secs(10), |s| {
        s.status == Status::Playing && s.time_pos.unwrap_or(0.0) >= 0.8
    });
    assert_eq!(steady.status, Status::Playing);
    let zero_reqs_before_handoff = server.zero_range_requests();

    // Wait past download + preprobe rejection + startup settle time.
    let playing = wait_snapshot(&session, Duration::from_secs(12), |s| {
        s.status == Status::Playing && s.time_pos.unwrap_or(0.0) >= 4.0
    });
    assert_eq!(playing.status, Status::Playing);
    assert!(playing.time_pos.unwrap_or(0.0) >= 4.0);

    let resolves = fs::read_to_string(&resolve_log)
        .map(|s| s.lines().count())
        .unwrap_or(0);
    assert_eq!(
        resolves, 1,
        "pre-commit handoff failure must keep the original stream alive without re-resolving"
    );
    assert_ne!(
        replay_query(&session).active_source_state,
        ReplayCacheSourceState::PlayingCached
    );
    assert_eq!(
        server.zero_range_requests(),
        zero_reqs_before_handoff,
        "live okpyt:// stream must stay active without any extra whole-stream request from offset 0 across pre-commit handoff failure"
    );
}

#[test]
fn scheduler_does_not_yield_loop_when_foreground_has_healthy_buffer_and_deduplicates_probe_on_resume()
 {
    let _guard = engine_lock();
    let fx = fixtures();
    let mut routes = HashMap::new();
    routes.insert("/1080p.mp4".to_owned(), fx.vod_1080p.clone());
    let server = RangeHttpServer::start(routes);

    let root = TestDir::new("scheduler_and_dedup");
    let cache_dir = root.path().join("cache");
    let yt_log = root.path().join("yt_calls.log");
    let dl_marker = root.path().join("dl_started.marker");
    let yt_dlp = root.path().join("fake-yt-dlp");
    let script = format!(
        r#"#!/usr/bin/env bash
set -eu
url="${{@: -1}}"
is_dump=0
is_flat=0
has_continue=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--flat-playlist" ]]; then is_flat=1; fi
  if [[ "${{!i}}" == "--continue" ]]; then has_continue=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  if [[ "$is_flat" == "1" ]]; then
    echo "replay_probe $url" >> "{yt_log}"
  else
    echo "url_resolve $url" >> "{yt_log}"
  fi
  vid="${{url##*v=}}"
  vid="${{vid%%&*}}"
  echo '{{"id":"'"$vid"'","title":"Deduplicate Probe Fixture","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"url":"{stream_url}"}}'
  exit 0
fi
vid="${{url##*v=}}"
vid="${{vid%%&*}}"
echo "download continue=$has_continue $url" >> "{yt_log}"
if [[ "$url" == *"healthybuf1"* ]]; then
  sleep 0.5
  out="$paths/media.mp4"
  cp "{vod}" "$out"
  printf 'OKP-OUTPUT\t"%s"\n' "$out"
  printf 'OKP-META\t%s\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n' "$vid"
  exit 0
fi
if [[ ! -f "{marker}" ]]; then
  printf 'part-data' > "$paths/media.mp4.part"
  touch "{marker}"
  sleep 20
fi
out="$paths/media.mp4"
cp "{vod}" "$out"
size=$(wc -c < "$out" | tr -d '[:space:]')
printf 'OKP-PROGRESS\t%s\t%s\t%s\n' "$size" "$size" "$size"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\t%s\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n' "$vid"
"#,
        yt_log = yt_log.display(),
        marker = dl_marker.display(),
        stream_url = server.url("/1080p.mp4"),
        vod = fx.vod_1080p.display(),
    );
    write_executable(&yt_dlp, script);

    let session = Session::new(&session_config(root.path(), cache_dir)).expect("session");
    configure_yt_dlp(&session, &yt_dlp);

    // 1. Healthy buffer (>8s) completes download in one attempt without yield loops.
    let healthy_url = "https://www.youtube.com/watch?v=healthybuf1";
    open_and_play(&session, healthy_url);
    assert!(
        wait_until(Duration::from_secs(30), || {
            let _ = session.drain_events();
            replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
        }),
        "expected healthy-buffer download to hand off to PlayingCached: replay={:?}, snap={:?}, log={:?}",
        replay_query(&session),
        session.snapshot(),
        fs::read_to_string(&yt_log).unwrap_or_default()
    );
    let log_a = fs::read_to_string(&yt_log).unwrap_or_default();
    assert_eq!(
        log_a.lines().filter(|l| l.starts_with("download ")).count(),
        1,
        "healthy >= 8s buffer must finish download in a single attempt without yielding: {log_a}"
    );
    assert_eq!(
        log_a
            .lines()
            .filter(|l| l.starts_with("replay_probe "))
            .count(),
        1
    );

    // 2. Yield triggered during playback seek resumes with --continue WITHOUT re-probing.
    let resume_url = "https://www.youtube.com/watch?v=resumededup";
    open_and_play(&session, resume_url);
    assert!(
        wait_until(Duration::from_secs(20), || dl_marker.exists()),
        "expected initial download attempt to start"
    );
    assert!(matches!(
        session.dispatch(&Command::Seek {
            seconds: 2.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        }),
        DispatchResult::Accepted { .. } | DispatchResult::Applied {}
    ));
    assert!(
        wait_until(Duration::from_secs(30), || {
            let _ = session.drain_events();
            replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
        }),
        "expected download to resume after yield and hand off: replay={:?}, snap={:?}, log={:?}",
        replay_query(&session),
        session.snapshot(),
        fs::read_to_string(&yt_log).unwrap_or_default()
    );
    let log_b = fs::read_to_string(&yt_log).unwrap_or_default();
    let resume_probes = log_b
        .lines()
        .filter(|l| l == &format!("replay_probe {resume_url}"))
        .count();
    let resume_downloads = log_b
        .lines()
        .filter(|l| l.starts_with("download ") && l.contains(resume_url))
        .count();
    assert_eq!(
        resume_probes, 1,
        "--flat-playlist metadata probe must execute at most once across yield and --continue resume: {log_b}"
    );
    assert_eq!(
        resume_downloads, 2,
        "expected initial attempt + --continue resumed attempt: {log_b}"
    );
}

#[test]
fn handoff_rejects_mismatched_duration_tracks_and_preserves_global_properties_after_file_end() {
    let _guard = engine_lock();
    let fx = fixtures();

    let root = TestDir::new("strict_parity_and_global_props");
    let dur_10s_mp4 = root.path().join("vod_10s.mp4");
    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1920x1080:rate=24:duration=10",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=10",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-crf",
        "34",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "24",
        "-c:a",
        "aac",
        "-b:a",
        "96k",
        "-movflags",
        "+faststart",
        &dur_10s_mp4.to_string_lossy(),
    ]);

    let lang_jpn_mp4 = root.path().join("vod_jpn.mp4");
    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1920x1080:rate=24:duration=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=30",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-crf",
        "34",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "24",
        "-c:a",
        "aac",
        "-b:a",
        "96k",
        "-metadata:s:a:0",
        "language=jpn",
        "-movflags",
        "+faststart",
        &lang_jpn_mp4.to_string_lossy(),
    ]);

    let lang_eng_mp4 = root.path().join("vod_eng.mp4");
    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1920x1080:rate=24:duration=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=30",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-crf",
        "34",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "24",
        "-c:a",
        "aac",
        "-b:a",
        "96k",
        "-metadata:s:a:0",
        "language=eng",
        "-movflags",
        "+faststart",
        &lang_eng_mp4.to_string_lossy(),
    ]);

    let mut routes = HashMap::new();
    routes.insert("/1080p.mp4".to_owned(), fx.vod_1080p.clone());
    routes.insert("/jpn.mp4".to_owned(), lang_jpn_mp4);
    routes.insert("/online_sub.srt".to_owned(), fx.srt_path.clone());
    let server = RangeHttpServer::start(routes);

    let yt_dlp = root.path().join("fake-yt-dlp");
    let script = format!(
        r#"#!/usr/bin/env bash
set -eu
url="${{@: -1}}"
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  if [[ "$url" == *"durmism1111"* ]]; then
    echo '{{"id":"durmism1111","title":"Duration Mismatch","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"url":"{vod_30}"}}'
  elif [[ "$url" == *"audmism1111"* ]]; then
    echo '{{"id":"audmism1111","title":"Audio Language Mismatch","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"url":"{vod_jpn}"}}'
  elif [[ "$url" == *"onlsub11111"* ]]; then
    echo '{{"id":"onlsub11111","title":"Online Subtitle Active","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"url":"{vod_30}"}}'
  else
    echo '{{"id":"globprop111","title":"Global Properties End","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"url":"{vod_30}"}}'
  fi
  exit 0
fi
out="$paths/media.mp4"
if [[ "$url" == *"durmism1111"* ]]; then
  cp "{vod_10s}" "$out"
  printf 'OKP-META\tdurmism1111\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
elif [[ "$url" == *"audmism1111"* ]]; then
  cp "{vod_eng}" "$out"
  printf 'OKP-META\taudmism1111\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
elif [[ "$url" == *"onlsub11111"* ]]; then
  cp "{vod_30_file}" "$out"
  printf 'OKP-META\tonlsub11111\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
else
  cp "{vod_30_file}" "$out"
  printf 'OKP-META\tglobprop111\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
fi
printf 'OKP-OUTPUT\t"%s"\n' "$out"
"#,
        vod_30 = server.url("/1080p.mp4"),
        vod_jpn = server.url("/jpn.mp4"),
        vod_10s = dur_10s_mp4.display(),
        vod_eng = lang_eng_mp4.display(),
        vod_30_file = fx.vod_1080p.display(),
    );
    write_executable(&yt_dlp, script);

    // 1. Duration mismatch (30s active vs 10s probed local MP4) rejects handoff fail-closed.
    {
        let sub_dir = root.path().join("sub_dur");
        let session = Session::new(&session_config(&sub_dir, sub_dir.join("cache"))).expect("s1");
        configure_yt_dlp(&session, &yt_dlp);
        open_and_play(&session, "https://www.youtube.com/watch?v=durmism1111");
        assert!(wait_until(Duration::from_secs(12), || {
            let _ = session.drain_events();
            let q = replay_query(&session);
            q.status == ReplayCacheStatusKind::Error && q.entry_count == 0 && !q.downloading
        }));
        let snap = wait_snapshot(&session, Duration::from_secs(5), |s| {
            s.time_pos.unwrap_or(0.0) >= 2.5
        });
        assert_eq!(snap.status, Status::Playing);
        assert_ne!(
            replay_query(&session).active_source_state,
            ReplayCacheSourceState::PlayingCached
        );
    }

    // 2. Audio track language mismatch (jpn active vs eng cached) rejects handoff fail-closed.
    {
        let sub_dir = root.path().join("sub_aud");
        let session = Session::new(&session_config(&sub_dir, sub_dir.join("cache"))).expect("s2");
        configure_yt_dlp(&session, &yt_dlp);
        open_and_play(&session, "https://www.youtube.com/watch?v=audmism1111");
        assert!(wait_until(Duration::from_secs(12), || {
            let _ = session.drain_events();
            let q = replay_query(&session);
            q.entry_count == 1 && !q.downloading
        }));
        let snap = wait_snapshot(&session, Duration::from_secs(5), |s| {
            s.time_pos.unwrap_or(0.0) >= 2.5
        });
        assert_eq!(snap.status, Status::Playing);
        assert_ne!(
            replay_query(&session).active_source_state,
            ReplayCacheSourceState::PlayingCached
        );
    }

    // 3. Active online external HTTP subtitle rejects handoff fail-closed.
    {
        let sub_dir = root.path().join("sub_online_srt");
        let session = Session::new(&session_config(&sub_dir, sub_dir.join("cache"))).expect("s3");
        configure_yt_dlp(&session, &yt_dlp);
        open_and_play(&session, "https://www.youtube.com/watch?v=onlsub11111");
        let _ = session.dispatch(&Command::AddSubtitle {
            path: server.url("/online_sub.srt"),
        });
        assert!(
            wait_until(Duration::from_secs(8), || {
                let s = session.snapshot();
                s.tracks
                    .iter()
                    .any(|t| t.kind == TrackKind::Subtitle && t.selected)
            }),
            "online external subtitle failed to attach"
        );
        assert!(wait_until(Duration::from_secs(12), || {
            let _ = session.drain_events();
            let q = replay_query(&session);
            q.entry_count == 1 && !q.downloading
        }));
        let snap = wait_snapshot(&session, Duration::from_secs(5), |s| {
            s.time_pos.unwrap_or(0.0) >= 2.5
        });
        assert_eq!(snap.status, Status::Playing);
        assert_ne!(
            replay_query(&session).active_source_state,
            ReplayCacheSourceState::PlayingCached
        );
    }

    // 4. Speed modified during cached playback survives file end onto the next playlist item.
    {
        let sub_dir = root.path().join("sub_global_props");
        let session = Session::new(&session_config(&sub_dir, sub_dir.join("cache"))).expect("s4");
        configure_yt_dlp(&session, &yt_dlp);
        let item_1 = MediaSource {
            kind: SourceKind::Url,
            location: "https://www.youtube.com/watch?v=globprop111".to_owned(),
            path_bytes: None,
        };
        let item_2 = MediaSource {
            kind: SourceKind::Local,
            location: fx.vod_360p.to_string_lossy().into_owned(),
            path_bytes: None,
        };
        assert!(matches!(
            session.dispatch(&Command::Playlist {
                action: PlaylistAction::Open {
                    sources: vec![item_1, item_2.clone()],
                    subtitles: Vec::new(),
                },
            }),
            DispatchResult::Accepted { .. } | DispatchResult::Applied {}
        ));
        unpause_when_loaded(&session);
        assert!(wait_until(Duration::from_secs(20), || {
            let _ = session.drain_events();
            replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
        }));

        // Modify playback speed AFTER cached handoff has committed.
        let modified_speed = 1.75;
        let _ = session.dispatch(&Command::SetSpeed {
            speed: modified_speed,
        });
        let cached_fast = wait_snapshot(&session, Duration::from_secs(5), |s| {
            s.speed.is_some_and(|sp| (sp - modified_speed).abs() < 1e-3)
        });
        assert!(
            cached_fast
                .speed
                .is_some_and(|sp| (sp - modified_speed).abs() < 1e-3)
        );

        // Seek near EOF and let the cached entry finish naturally into item_2.
        let _ = session.dispatch(&Command::Seek {
            seconds: 28.5,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        });
        let next_item = wait_snapshot(&session, Duration::from_secs(15), |s| {
            s.status == Status::Playing
                && s.source
                    .as_ref()
                    .is_some_and(|src| src.location == item_2.location)
        });
        assert_eq!(
            next_item.source.as_ref().map(|s| s.location.as_str()),
            Some(item_2.location.as_str())
        );
        assert!(
            next_item
                .speed
                .is_some_and(|sp| (sp - modified_speed).abs() < 1e-3),
            "speed changed during cached playback must survive file end onto next playlist item (got {:?})",
            next_item.speed
        );
    }
}

fn seek_ab_loop_a(session: &Session) -> Option<f64> {
    match session.query(&Query::SeekDetails {}) {
        QueryResult::SeekDetails { view } => view.ab_loop.a,
        other => panic!("expected SeekDetails query result, got {other:?}"),
    }
}

fn make_corrupt_tail_mp4(src: &Path, dst: &Path) {
    let mut raw = fs::read(src).expect("read source mp4");
    let mut pos = 0usize;
    let mut mdat_off = None;
    while pos + 8 <= raw.len() {
        let sz = u32::from_be_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
        assert!(sz >= 8, "valid mp4 box header");
        if &raw[pos + 4..pos + 8] == b"mdat" {
            mdat_off = Some(pos);
            break;
        }
        pos += sz;
    }
    let mdat_off = mdat_off.expect("top-level mdat box");
    let start_corrupt = (mdat_off + 8 + 64 * 1024).min(raw.len());
    for byte in &mut raw[start_corrupt..] {
        *byte = 0xFF;
    }
    fs::write(dst, &raw).expect("write corrupt-tail mp4");
}

fn make_truncated_mdat_mp4(src: &Path, dst: &Path, keep_pct: usize) {
    let raw = fs::read(src).expect("read source mp4");
    let mut pos = 0usize;
    let mut mdat_off = None;
    while pos + 8 <= raw.len() {
        let sz = u32::from_be_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
        assert!(sz >= 8, "valid mp4 box header");
        if &raw[pos + 4..pos + 8] == b"mdat" {
            mdat_off = Some(pos);
            break;
        }
        pos += sz;
    }
    let mdat_off = mdat_off.expect("top-level mdat box");
    let full_payload = raw.len().saturating_sub(mdat_off + 8);
    let keep_payload = (full_payload * keep_pct) / 100;
    let mut trunc = Vec::with_capacity(mdat_off + 8 + keep_payload);
    trunc.extend_from_slice(&raw[..mdat_off]);
    trunc.extend_from_slice(&((8 + keep_payload) as u32).to_be_bytes());
    trunc.extend_from_slice(b"mdat");
    trunc.extend_from_slice(&raw[mdat_off + 8..mdat_off + 8 + keep_payload]);
    fs::write(dst, &trunc).expect("write truncated-mdat mp4");
}

fn session_config_with_pcm(root: &Path, cache_dir: PathBuf, pcm_path: &Path) -> SessionConfig {
    let mut cfg = session_config(root, cache_dir);
    cfg.mpv_options.extend(
        [
            ("ao", "pcm"),
            ("ao-pcm-file", &pcm_path.to_string_lossy()),
            ("ao-pcm-waveheader", "no"),
        ]
        .into_iter()
        .map(|(name, value)| MpvOption {
            name: (*name).to_owned(),
            value: value.to_owned(),
        }),
    );
    cfg
}

fn pcm_non_zero_samples(pcm_path: &Path) -> usize {
    let Ok(bytes) = fs::read(pcm_path) else {
        return 0;
    };
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .filter(|&&c| i16::from_le_bytes(c) != 0)
        .count()
}

#[derive(Default, Clone, Debug)]
struct SplitPathStats {
    reqs: u64,
    bytes: u64,
    unbounded: u64,
}

struct SplitTrackedHttpServer {
    addr: String,
    stop: Arc<AtomicBool>,
    refusals: Arc<Mutex<HashSet<String>>>,
    path_stats: Arc<Mutex<HashMap<String, SplitPathStats>>>,
    handle: Option<JoinHandle<()>>,
}

impl SplitTrackedHttpServer {
    fn start(routes: HashMap<String, PathBuf>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind tracked split server");
        listener
            .set_nonblocking(true)
            .expect("set split listener nonblocking");
        let addr = listener.local_addr().unwrap().to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let refusals = Arc::new(Mutex::new(HashSet::new()));
        let path_stats: Arc<Mutex<HashMap<String, SplitPathStats>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let stop_bg = Arc::clone(&stop);
        let refusals_bg = Arc::clone(&refusals);
        let stats_bg = Arc::clone(&path_stats);
        let routes = Arc::new(routes);
        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let routes = Arc::clone(&routes);
                        let refusals = Arc::clone(&refusals_bg);
                        let stats = Arc::clone(&stats_bg);
                        thread::spawn(move || {
                            // Darwin inherits O_NONBLOCK from the listener.
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut buf = Vec::new();
                            let mut chunk = [0u8; 2048];
                            loop {
                                match stream.read(&mut chunk) {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        buf.extend_from_slice(&chunk[..n]);
                                        if buf.windows(4).any(|w| w == b"\r\n\r\n")
                                            || buf.len() > 16384
                                        {
                                            break;
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                            let req = String::from_utf8_lossy(&buf);
                            let mut lines = req.lines();
                            let Some(first) = lines.next() else { return };
                            let mut parts = first.split_whitespace();
                            let method = parts.next().unwrap_or("");
                            let raw_path = parts.next().unwrap_or("/");
                            let path = raw_path.split('?').next().unwrap_or(raw_path).to_owned();
                            let mut range_hdr: Option<String> = None;
                            for line in lines {
                                if let Some((k, v)) = line.split_once(':')
                                    && k.trim().eq_ignore_ascii_case("range")
                                {
                                    range_hdr = Some(v.trim().to_owned());
                                }
                            }
                            if refusals.lock().unwrap().contains(&path) {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                return;
                            }
                            let Some(file_path) = routes.get(&path) else {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                return;
                            };
                            let Ok(data) = fs::read(file_path) else {
                                return;
                            };
                            let total = data.len() as u64;
                            if total == 0 {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                return;
                            }
                            let bounded = range_hdr.as_deref().and_then(|hdr| {
                                let spec = hdr.strip_prefix("bytes=")?;
                                let (s, e) = spec.split_once('-')?;
                                if e.trim().is_empty() {
                                    return None;
                                }
                                let start: u64 = s.trim().parse().ok()?;
                                let end: u64 = e.trim().parse::<u64>().ok()?.min(total - 1);
                                (start <= end && end < total).then_some((start, end))
                            });
                            let (status, start, end, is_unbounded) = if let Some((s, e)) = bounded {
                                ("206 Partial Content", s, e, false)
                            } else if let Some(hdr) = range_hdr.as_deref()
                                && let Some(spec) = hdr.strip_prefix("bytes=")
                                && let Some((s, "")) = spec.split_once('-')
                                && let Ok(start) = s.trim().parse::<u64>()
                                && start < total
                            {
                                ("206 Partial Content", start, total - 1, true)
                            } else {
                                ("200 OK", 0, total - 1, true)
                            };
                            let body = if method.eq_ignore_ascii_case("HEAD") {
                                &[][..]
                            } else {
                                &data[start as usize..=end as usize]
                            };
                            let len = end - start + 1;
                            let header = if status.starts_with("206") {
                                format!(
                                    "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
                                )
                            } else {
                                format!(
                                    "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                                )
                            };
                            let _ = stream.write_all(header.as_bytes());
                            if !body.is_empty() {
                                let _ = stream.write_all(body);
                            }
                            let _ = stream.flush();
                            let mut map = stats.lock().unwrap();
                            let entry = map.entry(path).or_default();
                            entry.reqs += 1;
                            entry.bytes += body.len() as u64;
                            if method.eq_ignore_ascii_case("GET") && is_unbounded {
                                entry.unbounded += 1;
                            }
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            stop,
            refusals,
            path_stats,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    fn refuse_path(&self, path: &str) {
        self.refusals.lock().unwrap().insert(path.to_owned());
    }

    fn path_stats(&self, path: &str) -> SplitPathStats {
        self.path_stats
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .unwrap_or_default()
    }
}

impl Drop for SplitTrackedHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn v3_red_p1_1_pre_commit_target_failure_preserves_live_playback_without_reopen() {
    let _guard = engine_lock();
    let fx = fixtures();
    let root = TestDir::new("v3_red_p1_1");
    let cache_dir = root.path().join("cache");
    let pcm_path = root.path().join("pcm.raw");
    let bad_target_mp4 = root.path().join("corrupt_after_start.mp4");
    make_corrupt_tail_mp4(&fx.vod_1080p, &bad_target_mp4);
    let vod_len = fs::metadata(&fx.vod_1080p).unwrap().len();

    let mut routes = HashMap::new();
    routes.insert("/1080p.mp4".to_owned(), fx.vod_1080p.clone());
    let server = RangeHttpServer::start(routes);

    let gate = root.path().join("allow_dl");
    let resolve_log = root.path().join("resolves.log");
    let yt_dlp = root.path().join("fake-yt-dlp");
    let script = format!(
        r#"#!/usr/bin/env bash
set -eu
is_dump=0
is_flat=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--flat-playlist" ]]; then is_flat=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  if [[ "$is_flat" == "0" ]]; then
    echo "resolve" >> "{resolve_log}"
  fi
  echo '{{"id":"v3p1keep111","title":"P1 Keep Source","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"filesize":{vod_len},"availability":"public","is_live":false,"url":"{stream_url}"}}'
  exit 0
fi
for _ in $(seq 1 600); do
  if [[ -f "{gate}" ]]; then break; fi
  sleep 0.05
done
out="$paths/media.mp4"
cp "{bad_vod}" "$out"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\tv3p1keep111\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
"#,
        resolve_log = resolve_log.display(),
        vod_len = vod_len,
        stream_url = server.url("/1080p.mp4"),
        gate = gate.display(),
        bad_vod = bad_target_mp4.display(),
    );
    write_executable(&yt_dlp, script);

    let session = Session::new_with_loopback_okpyt(&session_config_with_pcm(
        root.path(),
        cache_dir,
        &pcm_path,
    ))
    .expect("session");
    configure_yt_dlp(&session, &yt_dlp);
    let item_1 = MediaSource {
        kind: SourceKind::Url,
        location: "https://www.youtube.com/watch?v=v3p1keep111".to_owned(),
        path_bytes: None,
    };
    let item_2 = MediaSource {
        kind: SourceKind::Local,
        location: fx.vod_360p.to_string_lossy().into_owned(),
        path_bytes: None,
    };
    assert!(matches!(
        session.dispatch(&Command::Playlist {
            action: PlaylistAction::Open {
                sources: vec![item_1.clone(), item_2.clone()],
                subtitles: Vec::new(),
            },
        }),
        DispatchResult::Accepted { .. } | DispatchResult::Applied {}
    ));
    unpause_when_loaded(&session);

    let ready = wait_snapshot(&session, Duration::from_secs(10), |s| {
        s.status == Status::Playing && s.time_pos.unwrap_or(0.0) >= 2.5
    });
    assert!(ready.time_pos.unwrap_or(0.0) >= 2.5);
    let pcm_before = pcm_non_zero_samples(&pcm_path);
    assert!(
        pcm_before > 0,
        "expected real audio PCM samples before failed handoff"
    );
    let zero_before = server.zero_range_requests();
    fs::write(&gate, b"go").expect("release fake download");

    let continued = wait_snapshot(&session, Duration::from_secs(12), |s| {
        s.status == Status::Playing && s.time_pos.unwrap_or(0.0) >= 7.0
    });
    assert_eq!(
        continued.source.as_ref().map(|s| s.location.as_str()),
        Some(item_1.location.as_str()),
        "failed local target before commit must never advance queue to item_2"
    );
    assert!(
        continued.time_pos.unwrap_or(0.0) >= 7.0,
        "live stream must continue advancing uninterrupted"
    );
    let pcm_after = pcm_non_zero_samples(&pcm_path);
    assert!(
        pcm_after > pcm_before,
        "audio PCM must keep advancing across rejected pre-commit target ({pcm_before} -> {pcm_after})"
    );
    let resolves = fs::read_to_string(&resolve_log)
        .map(|s| s.lines().count())
        .unwrap_or(0);
    assert_eq!(
        resolves, 1,
        "pre-commit target failure must NOT stop active playback and re-resolve item"
    );
    assert_eq!(
        server.zero_range_requests(),
        zero_before,
        "pre-commit target failure must NOT trigger a fresh whole-stream HTTP request"
    );
    assert_ne!(
        replay_query(&session).active_source_state,
        ReplayCacheSourceState::PlayingCached
    );

    // Sub-case A: Split A/V last-step file disappearance right after publish on okpyt://.
    for attempt in 1..=3 {
        let root_a = TestDir::new("v3_red_p1_1_split_missing");
        let cache_a = root_a.path().join("cache");
        let pcm_a = root_a.path().join("pcm_a.raw");

        let video_only = root_a.path().join("video_only.mp4");
        run_ffmpeg(&[
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=24:duration=30",
            "-an",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "34",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "24",
            "-movflags",
            "+faststart",
            &video_only.to_string_lossy(),
        ]);
        let audio_only = root_a.path().join("audio_only.m4a");
        run_ffmpeg(&[
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=30",
            "-vn",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            "-movflags",
            "+faststart",
            &audio_only.to_string_lossy(),
        ]);
        let merged_av = root_a.path().join("merged.mp4");
        run_ffmpeg(&[
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            &video_only.to_string_lossy(),
            "-i",
            &audio_only.to_string_lossy(),
            "-c",
            "copy",
            "-movflags",
            "+faststart",
            &merged_av.to_string_lossy(),
        ]);

        let v_len = fs::metadata(&video_only).unwrap().len();
        let a_len = fs::metadata(&audio_only).unwrap().len();
        let video_only_path = video_only.clone();
        let audio_only_path = audio_only.clone();
        let mut routes_a = HashMap::new();
        routes_a.insert("/video.mp4".to_owned(), video_only);
        routes_a.insert("/audio.m4a".to_owned(), audio_only);
        let server_a = SplitTrackedHttpServer::start(routes_a);

        let gate_a = root_a.path().join("allow_dl");
        let resolve_log_a = root_a.path().join("resolves.log");
        let yt_dlp_a = root_a.path().join("fake-yt-dlp");
        let script_a = format!(
            r#"#!/usr/bin/env bash
set -eu
is_dump=0
is_flat=0
has_keep_video=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--flat-playlist" ]]; then is_flat=1; fi
  if [[ "${{!i}}" == "--keep-video" ]]; then has_keep_video=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  if [[ "$is_flat" == "0" ]]; then echo "resolve" >> "{resolve_log}"; fi
  cat <<JSON
{{"id":"v3spllast11","title":"Split Last Step Missing","duration":30.0,"height":720,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"requested_formats":[{{"url":"{video_url}","ext":"mp4","vcodec":"avc1","acodec":"none","height":720,"fps":24.0,"filesize":{v_len}}},{{"url":"{audio_url}","ext":"m4a","vcodec":"none","acodec":"mp4a","filesize":{a_len}}}]}}
JSON
  exit 0
fi
for _ in $(seq 1 600); do
  if [[ -f "{gate}" ]]; then break; fi
  sleep 0.05
done
out="$paths/media.mp4"
cp "{merged}" "$out"
if [[ "$has_keep_video" == "1" ]]; then
  cp "{v_only}" "$paths/media.f137.mp4"
  cp "{a_only}" "$paths/media.f140.m4a"
fi
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\tv3spllast11\t30.0\t720\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
printf 'OKP-TRACKS\t["137","140"]\t["mp4","m4a"]\t["avc1","none"]\t["none","mp4a"]\n'
"#,
            resolve_log = resolve_log_a.display(),
            video_url = server_a.url("/video.mp4"),
            audio_url = server_a.url("/audio.m4a"),
            v_len = v_len,
            a_len = a_len,
            gate = gate_a.display(),
            merged = merged_av.display(),
            v_only = video_only_path.display(),
            a_only = audio_only_path.display(),
        );
        write_executable(&yt_dlp_a, script_a);

        let session_a = Session::new_with_loopback_okpyt(&session_config_with_pcm(
            root_a.path(),
            cache_a.clone(),
            &pcm_a,
        ))
        .expect("split last-step session");
        configure_yt_dlp(&session_a, &yt_dlp_a);
        let s_item_1 = MediaSource {
            kind: SourceKind::Url,
            location: "https://www.youtube.com/watch?v=v3spllast11".to_owned(),
            path_bytes: None,
        };
        let s_item_2 = MediaSource {
            kind: SourceKind::Local,
            location: fx.vod_360p.to_string_lossy().into_owned(),
            path_bytes: None,
        };
        assert!(matches!(
            session_a.dispatch(&Command::Playlist {
                action: PlaylistAction::Open {
                    sources: vec![s_item_1.clone(), s_item_2],
                    subtitles: Vec::new(),
                },
            }),
            DispatchResult::Accepted { .. } | DispatchResult::Applied {}
        ));
        unpause_when_loaded(&session_a);
        assert!(
            wait_until(Duration::from_secs(10), || {
                let s = session_a.snapshot();
                let _ = session_a.drain_events();
                s.status == Status::Playing
                    && s.time_pos.unwrap_or(0.0) >= 2.0
                    && pcm_non_zero_samples(&pcm_a) > 0
            }),
            "expected split stream to advance past 2s with live PCM audio"
        );
        let pcm_before_a = pcm_non_zero_samples(&pcm_a);
        assert!(pcm_before_a > 0);

        fs::write(&gate_a, b"go").expect("release split last-step download");
        // Remove the files after publication, while the handoff can still reject them.
        let publish_deadline = Instant::now() + Duration::from_secs(12);
        let mut published = false;
        let mut last_unpublished = Instant::now();
        while Instant::now() < publish_deadline {
            let _ = session_a.drain_events();
            let polled_at = Instant::now();
            if replay_query(&session_a).entry_count == 1 {
                published = true;
                break;
            }
            last_unpublished = polled_at;
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(published, "expected replay cache publish for v3spllast11");
        if replay_query(&session_a).active_source_state == ReplayCacheSourceState::PlayingCached {
            let gap = last_unpublished.elapsed();
            assert!(
                gap > Duration::from_millis(100) && attempt < 3,
                "split handoff committed before removal on attempt {attempt} (poll gap {gap:?})"
            );
            continue;
        }
        let files_dir_a = cache_a.join("replay-cache/files");
        if let Ok(entries) = fs::read_dir(&files_dir_a) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() {
                    let _ = fs::remove_file(&p);
                } else if p.is_dir() {
                    let _ = fs::remove_dir_all(&p);
                }
            }
        }

        let continued_a = wait_snapshot(&session_a, Duration::from_secs(12), |s| {
            s.status == Status::Playing && s.time_pos.unwrap_or(0.0) >= 7.0
        });
        assert_eq!(
            continued_a.source.as_ref().map(|s| s.location.as_str()),
            Some(s_item_1.location.as_str()),
            "split A/V last-step missing target must NEVER advance queue to item_2"
        );
        assert!(continued_a.time_pos.unwrap_or(0.0) >= 7.0);
        assert!(pcm_non_zero_samples(&pcm_a) > pcm_before_a);
        assert_eq!(
            fs::read_to_string(&resolve_log_a)
                .map(|s| s.lines().count())
                .unwrap_or(0),
            1,
            "split A/V last-step failure must NEVER stop item_1 and re-resolve"
        );
        assert_eq!(server_a.path_stats("/video.mp4").unbounded, 0);
        assert_eq!(server_a.path_stats("/audio.m4a").unbounded, 0);
        assert_ne!(
            replay_query(&session_a).active_source_state,
            ReplayCacheSourceState::PlayingCached
        );
        break;
    }

    // Sub-case B: Split A/V companion audio mismatch must stay atomic and consistent.
    {
        let root_b = TestDir::new("v3_red_p1_1_split_audio_mismatch");
        let cache_b = root_b.path().join("cache");
        let pcm_b = root_b.path().join("pcm_b.raw");

        let video_only = root_b.path().join("video_only.mp4");
        run_ffmpeg(&[
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=24:duration=30",
            "-an",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "34",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "24",
            "-movflags",
            "+faststart",
            &video_only.to_string_lossy(),
        ]);
        let audio_440 = root_b.path().join("audio_440.m4a");
        run_ffmpeg(&[
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=30",
            "-vn",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            "-movflags",
            "+faststart",
            &audio_440.to_string_lossy(),
        ]);
        let audio_880 = root_b.path().join("audio_880.m4a");
        run_ffmpeg(&[
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:sample_rate=48000:duration=30",
            "-vn",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            "-movflags",
            "+faststart",
            &audio_880.to_string_lossy(),
        ]);
        let merged_av = root_b.path().join("merged.mp4");
        run_ffmpeg(&[
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            &video_only.to_string_lossy(),
            "-i",
            &audio_440.to_string_lossy(),
            "-c",
            "copy",
            "-movflags",
            "+faststart",
            &merged_av.to_string_lossy(),
        ]);

        let v_len = fs::metadata(&video_only).unwrap().len();
        let a_len = fs::metadata(&audio_440).unwrap().len();
        let video_only_path = video_only.clone();
        let mut routes_b = HashMap::new();
        routes_b.insert("/video.mp4".to_owned(), video_only);
        routes_b.insert("/audio.m4a".to_owned(), audio_440);
        let server_b = SplitTrackedHttpServer::start(routes_b);

        let yt_dlp_b = root_b.path().join("fake-yt-dlp");
        let script_b = format!(
            r#"#!/usr/bin/env bash
set -eu
is_dump=0
has_keep_video=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--keep-video" ]]; then has_keep_video=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  cat <<JSON
{{"id":"v3splmism11","title":"Split Companion Audio Mismatch","duration":30.0,"height":720,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"requested_formats":[{{"url":"{video_url}","ext":"mp4","vcodec":"avc1","acodec":"none","height":720,"fps":24.0,"filesize":{v_len}}},{{"url":"{audio_url}","ext":"m4a","vcodec":"none","acodec":"mp4a","filesize":{a_len}}}]}}
JSON
  exit 0
fi
out="$paths/media.mp4"
cp "{merged}" "$out"
if [[ "$has_keep_video" == "1" ]]; then
  cp "{v_only}" "$paths/media.f137.mp4"
  cp "{a_bad}" "$paths/media.f140.m4a"
fi
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\tv3splmism11\t30.0\t720\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
printf 'OKP-TRACKS\t["137","140"]\t["mp4","m4a"]\t["avc1","none"]\t["none","mp4a"]\n'
"#,
            video_url = server_b.url("/video.mp4"),
            audio_url = server_b.url("/audio.m4a"),
            v_len = v_len,
            a_len = a_len,
            merged = merged_av.display(),
            v_only = video_only_path.display(),
            a_bad = audio_880.display(),
        );
        write_executable(&yt_dlp_b, script_b);

        let session_b = Session::new_with_loopback_okpyt(&session_config_with_pcm(
            root_b.path(),
            cache_b,
            &pcm_b,
        ))
        .expect("split mismatch session");
        configure_yt_dlp(&session_b, &yt_dlp_b);
        open_and_play(&session_b, "https://www.youtube.com/watch?v=v3splmism11");

        let settled = wait_until(Duration::from_secs(12), || {
            let _ = session_b.drain_events();
            replay_query(&session_b).active_source_state == ReplayCacheSourceState::PlayingCached
        });
        let v_mid = server_b.path_stats("/video.mp4");
        let a_mid = server_b.path_stats("/audio.m4a");
        assert!(v_mid.reqs > 0 && a_mid.reqs > 0);

        let _ = session_b.dispatch(&Command::Seek {
            seconds: 16.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        });
        let _ = wait_snapshot(&session_b, Duration::from_secs(6), |s| {
            s.status == Status::Playing && s.time_pos.unwrap_or(0.0) >= 15.0
        });
        let _ = session_b.dispatch(&Command::Seek {
            seconds: 3.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        });
        let _ = wait_snapshot(&session_b, Duration::from_secs(6), |s| {
            s.status == Status::Playing && s.time_pos.unwrap_or(99.0) < 9.0
        });

        let v_end = server_b.path_stats("/video.mp4");
        let a_end = server_b.path_stats("/audio.m4a");
        if settled {
            // If fallback cutover replaced both streams cleanly, neither stream may remain on HTTP.
            assert_eq!(
                (v_end.reqs, v_end.bytes),
                (v_mid.reqs, v_mid.bytes),
                "video stream must not issue HTTP requests after PlayingCached cutover"
            );
            assert_eq!(
                (a_end.reqs, a_end.bytes),
                (a_mid.reqs, a_mid.bytes),
                "companion mismatch must NEVER partially attach video while leaving audio on HTTP"
            );
        } else {
            // If handoff refused, both streams stay active and balanced without partial attach.
            assert!(v_end.reqs >= v_mid.reqs && a_end.reqs >= a_mid.reqs);
        }
        assert!(pcm_non_zero_samples(&pcm_b) > 0);
    }
}

#[test]
fn v3_red_p1_2_post_commit_fallback_preserves_recovery_budget_and_audio_off() {
    let _guard = engine_lock();
    let fx = fixtures();
    let root = TestDir::new("v3_red_p1_2");
    let cache_dir = root.path().join("cache");
    let pcm_path = root.path().join("pcm.raw");
    let trunc_init = root.path().join("trunc10.mp4");
    make_truncated_mdat_mp4(&fx.vod_1080p, &trunc_init, 10);
    let trunc_mp4 = root.path().join("trunc60.mp4");
    make_truncated_mdat_mp4(&fx.vod_1080p, &trunc_mp4, 60);
    let vod_len = fs::metadata(&fx.vod_1080p).unwrap().len();

    let mut routes = HashMap::new();
    routes.insert("/init_eof.mp4".to_owned(), trunc_init);
    routes.insert("/stream1080.mp4".to_owned(), fx.vod_1080p.clone());
    let server = RangeHttpServer::start(routes);

    let gate = root.path().join("allow_dl");
    let resolve_log = root.path().join("resolves.log");
    let dl_log = root.path().join("downloads.log");
    let yt_dlp = root.path().join("fake-yt-dlp");
    let script = format!(
        r#"#!/usr/bin/env bash
set -eu
is_dump=0
is_flat=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--flat-playlist" ]]; then is_flat=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" && "$is_flat" == "0" ]]; then
  echo "resolve" >> "{resolve_log}"
  n=$(wc -l < "{resolve_log}" | tr -d ' ')
  if [[ "$n" == "1" ]]; then
    target="{init_eof}"
  else
    target="{good_url}"
  fi
  echo '{{"id":"v3p12bdgt11","title":"Spent Recovery Budget","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"filesize":{vod_len},"availability":"public","is_live":false,"url":"'"$target"'"}}'
  exit 0
fi
if [[ "$is_dump" == "1" ]]; then
  echo '{{"id":"v3p12bdgt11","title":"Spent Recovery Budget","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"filesize":{vod_len},"availability":"public","is_live":false,"url":"{good_url}"}}'
  exit 0
fi
echo "download" >> "{dl_log}"
for _ in $(seq 1 600); do
  if [[ -f "{gate}" ]]; then break; fi
  sleep 0.05
done
out="$paths/media.mp4"
cp "{trunc_vod}" "$out"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\tv3p12bdgt11\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
"#,
        resolve_log = resolve_log.display(),
        dl_log = dl_log.display(),
        vod_len = vod_len,
        init_eof = server.url("/init_eof.mp4"),
        good_url = server.url("/stream1080.mp4"),
        gate = gate.display(),
        trunc_vod = trunc_mp4.display(),
    );
    write_executable(&yt_dlp, script);

    let session = Session::new_with_loopback_okpyt(&session_config_with_pcm(
        root.path(),
        cache_dir,
        &pcm_path,
    ))
    .expect("session");
    configure_yt_dlp(&session, &yt_dlp);
    open_and_play(&session, "https://www.youtube.com/watch?v=v3p12bdgt11");

    // Wait for Resolve 1 (/init_eof.mp4) to start playing, then speed through its 3s EOF so
    // session.stream_recovery_used becomes true on Resolve 2 (/stream1080.mp4).
    let _ = wait_snapshot(&session, Duration::from_secs(10), |s| {
        s.status == Status::Playing
    });
    let _ = session.dispatch(&Command::SetSpeed { speed: 2.5 });
    assert!(
        wait_until(Duration::from_secs(15), || {
            let _ = session.drain_events();
            let resolves = fs::read_to_string(&resolve_log)
                .map(|s| s.lines().count())
                .unwrap_or(0);
            resolves >= 2 && session.snapshot().status == Status::Playing
        }),
        "expected initial premature-EOF #1333 recovery to reach playing on Resolve 2"
    );
    let _ = session.dispatch(&Command::SetSpeed { speed: 1.0 });
    let pre_audio_snap = wait_snapshot(&session, Duration::from_secs(12), |s| {
        s.time_pos.unwrap_or(0.0) >= 0.5
            && pcm_non_zero_samples(&pcm_path) > 0
            && s.tracks
                .iter()
                .any(|t| t.kind == TrackKind::Audio && t.selected)
    });
    let initial_audio_id = pre_audio_snap
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Audio && t.selected)
        .map(|t| t.id)
        .expect("initial audio track selected");

    // Set audio delay while audio is active (SetDelay rejects when Audio Off), then apply Audio Off, 1.5x speed, external SRT, subtitle delay, and A-B loop endpoint A.
    assert_eq!(
        session.dispatch(&Command::AudioSettings {
            action: AudioSettingsAction::SetDelay { seconds: 0.08 },
        }),
        DispatchResult::Applied {}
    );
    assert!(
        wait_until(Duration::from_secs(8), || {
            let _ = session.drain_events();
            audio_delay_query(&session).is_some_and(|d| (d - 0.08).abs() < 0.02)
        }),
        "expected initial audio delay ~0.08, got {:?}",
        audio_delay_query(&session)
    );
    let _ = session.dispatch(&Command::SelectTrack {
        kind: TrackKind::Audio,
        id: None,
    });
    let _ = session.dispatch(&Command::AddSubtitle {
        path: fx.srt_path.to_string_lossy().into_owned(),
    });
    let _ = session.dispatch(&Command::SetSubtitleDelay { seconds: 0.35 });
    let _ = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::ToggleAbLoop {},
    });
    let pre_snap = wait_snapshot(&session, Duration::from_secs(12), |s| {
        !s.tracks
            .iter()
            .any(|t| t.kind == TrackKind::Audio && t.selected)
            && s.tracks
                .iter()
                .any(|t| t.kind == TrackKind::Subtitle && t.selected)
            && (s.subtitle_delay - 0.35).abs() < 0.02
    });
    assert!(
        !pre_snap
            .tracks
            .iter()
            .any(|t| t.kind == TrackKind::Audio && t.selected),
        "Audio Off must be active before handoff"
    );
    let mut pcm_when_audio_off = pcm_non_zero_samples(&pcm_path);
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(250));
        let next = pcm_non_zero_samples(&pcm_path);
        if next == pcm_when_audio_off {
            break;
        }
        pcm_when_audio_off = next;
    }
    let _ = session.dispatch(&Command::SetSpeed { speed: TEST_SPEED });

    fs::write(&gate, b"go").expect("release trunc download");
    assert!(
        wait_until(Duration::from_secs(30), || {
            let _ = session.drain_events();
            replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
        }),
        "expected cached handoff to commit: replay={:?}, snap={:?}, dls={:?}",
        replay_query(&session),
        session.snapshot(),
        fs::read_to_string(&dl_log).unwrap_or_default()
    );
    let reqs_at_cached = server.stats().0;
    let ab_a =
        seek_ab_loop_a(&session).expect("cached handoff commit must preserve A-B loop point A");

    // Close [A, B] after commit near ab_a so CI load drift cannot push ab_b close to the ~18s
    // truncated EOF and trip premature_vod_end's 2s post-seek guard.
    let _ = session.dispatch(&Command::SetSpeed { speed: 1.0 });
    if session.snapshot().time_pos.unwrap_or(0.0) > ab_a + 2.0 {
        let _ = session.dispatch(&Command::Seek {
            seconds: ab_a + 0.6,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        });
    }
    let _ = wait_snapshot(&session, Duration::from_secs(8), |s| {
        s.time_pos
            .is_some_and(|p| p >= ab_a + 0.5 && p <= ab_a + 3.0)
    });
    let _ = session.dispatch(&Command::SeekDetails {
        action: SeekDetailsAction::ToggleAbLoop {},
    });
    let mut ab_b_opt = None;
    assert!(
        wait_until(Duration::from_secs(8), || {
            let _ = session.drain_events();
            if let QueryResult::SeekDetails { view } = session.query(&Query::SeekDetails {}) {
                ab_b_opt = view.ab_loop.b;
            }
            ab_b_opt.is_some()
        }),
        "expected ab_loop.b after second ToggleAbLoop"
    );
    let ab_b = ab_b_opt.expect("ab_loop.b");
    let jump_past_b = ab_b + 1.0;
    let _ = session.dispatch(&Command::Seek {
        seconds: jump_past_b,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Exact,
    });
    let seek_at = Instant::now();
    let mut sped_up = false;
    let fell_back = wait_until(Duration::from_secs(25), || {
        let _ = session.drain_events();
        if !sped_up && seek_at.elapsed() >= Duration::from_millis(2200) {
            let _ = session.dispatch(&Command::SetSpeed { speed: 2.5 });
            sped_up = true;
        }
        session.snapshot().status == Status::Playing
            && replay_query(&session).active_source_state != ReplayCacheSourceState::PlayingCached
            && server.stats().0 > reqs_at_cached
    });
    let diag_snap = session.snapshot();
    let diag_rc = replay_query(&session);
    let diag_resolves = fs::read_to_string(&resolve_log)
        .map(|s| s.lines().count())
        .unwrap_or(0);
    let diag_reqs = server.stats().0;
    let diag_ab_a = seek_ab_loop_a(&session);
    assert!(
        fell_back,
        "expected post-commit premature EOF fallback to online stream (status={:?}, pos={:?}, src_state={:?}, resolves={}, reqs_before={}, reqs_now={}, ab_a={:?}, ab_b={:?}, jump_past_b={})",
        diag_snap.status,
        diag_snap.time_pos,
        diag_rc.active_source_state,
        diag_resolves,
        reqs_at_cached,
        diag_reqs,
        diag_ab_a,
        ab_b,
        jump_past_b
    );
    assert!(
        (2..=3).contains(&diag_resolves),
        "expected reused stream (2) or single recovery resolve (3), got {diag_resolves}"
    );
    let resolves_after_fallback = diag_resolves;

    // Wait for libmpv's async post-rollback property updates (Audio Off + sub-delay) to settle.
    let post_snap = wait_snapshot(&session, Duration::from_secs(10), |s| {
        s.status == Status::Playing
            && !s
                .tracks
                .iter()
                .any(|t| t.kind == TrackKind::Audio && t.selected)
            && (s.subtitle_delay - 0.35).abs() < 0.02
    });
    assert!(
        !post_snap
            .tracks
            .iter()
            .any(|t| t.kind == TrackKind::Audio && t.selected),
        "post-commit fallback must preserve explicit Audio Off"
    );
    let pcm_after_fallback = pcm_non_zero_samples(&pcm_path);
    assert_eq!(
        pcm_after_fallback, pcm_when_audio_off,
        "explicit Audio Off must emit silence across cached handoff AND post-commit online fallback"
    );
    assert!(
        (post_snap.subtitle_delay - 0.35).abs() < 0.02,
        "post-commit fallback must preserve subtitle delay: {:?}",
        post_snap.subtitle_delay
    );
    assert!(
        seek_ab_loop_a(&session).is_some(),
        "post-commit fallback must preserve A-B loop point A"
    );
    let dls = fs::read_to_string(&dl_log)
        .map(|s| s.lines().count())
        .unwrap_or(0);
    assert_eq!(
        dls, 1,
        "post-commit fallback must not re-arm yt-dlp download"
    );

    // Re-enable audio and verify audio_delay survived both cached handoff and post-commit fallback underneath Audio Off.
    let _ = session.dispatch(&Command::SelectTrack {
        kind: TrackKind::Audio,
        id: Some(initial_audio_id),
    });
    assert!(
        wait_until(Duration::from_secs(6), || {
            let _ = session.drain_events();
            audio_delay_query(&session).is_some()
        }),
        "expected audio delay to become visible after re-enabling audio"
    );
    assert!(
        audio_delay_query(&session).is_some_and(|d| (d - 0.08).abs() < 0.02),
        "post-commit fallback must preserve audio delay: {:?}",
        audio_delay_query(&session)
    );

    // Now refuse /stream1080.mp4 and seek past cache: because the #1333 budget was ALREADY spent
    // on Resolve 1->2 before handoff, post-commit fallback MUST NOT grant another Resolve 4.
    server.refuse_path("/stream1080.mp4");
    let _ = session.dispatch(&Command::Seek {
        seconds: 22.0,
        mode: SeekMode::Absolute,
        precision: SeekPrecision::Keyframe,
    });
    thread::sleep(Duration::from_secs(2));
    let _ = session.drain_events();
    let final_resolves = fs::read_to_string(&resolve_log)
        .map(|s| s.lines().count())
        .unwrap_or(0);
    assert_eq!(
        final_resolves, resolves_after_fallback,
        "already-spent stream recovery budget must NOT reset after post-commit fallback"
    );
}

#[test]
fn v3_red_p1_3_rejected_mismatch_never_reopens_from_history_or_fresh_session() {
    let _guard = engine_lock();
    let fx = fixtures();
    let root = TestDir::new("v3_red_p1_3");

    let dur_10s_mp4 = root.path().join("vod_10s.mp4");
    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1920x1080:rate=24:duration=10",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=10",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-crf",
        "34",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "24",
        "-c:a",
        "aac",
        "-b:a",
        "96k",
        "-movflags",
        "+faststart",
        &dur_10s_mp4.to_string_lossy(),
    ]);

    let lang_dual_mp4 = root.path().join("vod_dual_jpn_eng.mp4");
    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1920x1080:rate=24:duration=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=660:sample_rate=48000:duration=30",
        "-map",
        "0:v:0",
        "-map",
        "1:a:0",
        "-map",
        "2:a:0",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-crf",
        "34",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "24",
        "-c:a",
        "aac",
        "-b:a",
        "96k",
        "-metadata:s:a:0",
        "language=eng",
        "-metadata:s:a:1",
        "language=jpn",
        "-disposition:a:0",
        "0",
        "-disposition:a:1",
        "default",
        "-movflags",
        "+faststart",
        &lang_dual_mp4.to_string_lossy(),
    ]);

    let lang_eng_only_mp4 = root.path().join("vod_eng_only.mp4");
    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1920x1080:rate=24:duration=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=660:sample_rate=48000:duration=30",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-crf",
        "34",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "24",
        "-c:a",
        "aac",
        "-b:a",
        "96k",
        "-metadata:s:a:0",
        "language=eng",
        "-movflags",
        "+faststart",
        &lang_eng_only_mp4.to_string_lossy(),
    ]);

    let mut routes = HashMap::new();
    routes.insert("/1080p.mp4".to_owned(), fx.vod_1080p.clone());
    routes.insert("/dual_jpn_eng.mp4".to_owned(), lang_dual_mp4);
    let server = RangeHttpServer::start(routes);

    let yt_dlp = root.path().join("fake-yt-dlp");
    let script = format!(
        r#"#!/usr/bin/env bash
set -eu
url="${{@: -1}}"
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  if [[ "$url" == *"v3durmism11"* ]]; then
    echo '{{"id":"v3durmism11","title":"Duration Mismatch v3","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"url":"{vod_30}"}}'
  else
    echo '{{"id":"v3audmism11","title":"Audio Language Mismatch v3","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"url":"{vod_dual}"}}'
  fi
  exit 0
fi
out="$paths/media.mp4"
if [[ "$url" == *"v3durmism11"* ]]; then
  cp "{vod_10s}" "$out"
  printf 'OKP-META\tv3durmism11\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
else
  cp "{vod_eng}" "$out"
  printf 'OKP-META\tv3audmism11\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
fi
printf 'OKP-OUTPUT\t"%s"\n' "$out"
"#,
        vod_30 = server.url("/1080p.mp4"),
        vod_dual = server.url("/dual_jpn_eng.mp4"),
        vod_10s = dur_10s_mp4.display(),
        vod_eng = lang_eng_only_mp4.display(),
    );
    write_executable(&yt_dlp, script);

    // Part A: Duration-mismatched 10s file vs declared 30s must NOT publish or play on reopen/fresh session.
    {
        let prof = root.path().join("prof_dur");
        let dur_url = "https://www.youtube.com/watch?v=v3durmism11";
        {
            let session = Session::new(&session_config(&prof, prof.join("cache"))).expect("s_dur");
            configure_yt_dlp(&session, &yt_dlp);
            open_and_play(&session, dur_url);
            thread::sleep(Duration::from_secs(3));
            let _ = session.drain_events();
            let q = replay_query(&session);
            assert_eq!(
                q.entry_count, 0,
                "duration-mismatched file must not be published into Replay Cache / History"
            );
            assert_ne!(q.active_source_state, ReplayCacheSourceState::PlayingCached);

            // Reopen in same session must still stream the real 30s video, NOT PlayingCached 10s copy.
            let _ = session.dispatch(&Command::Close {});
            let _ = wait_snapshot(&session, Duration::from_secs(5), |s| {
                s.status == Status::Idle
            });
            open_and_play(&session, dur_url);
            let reopened =
                wait_snapshot(&session, Duration::from_secs(8), |s| s.duration.is_some());
            assert_ne!(
                replay_query(&session).active_source_state,
                ReplayCacheSourceState::PlayingCached,
                "same-session reopen must not serve duration-mismatched file"
            );
            assert!(
                reopened.duration.unwrap_or(0.0) >= 25.0,
                "expected ~30s stream duration, got {:?}",
                reopened.duration
            );
        }
        // Fresh Session on same profile must also not serve the rejected 10s file.
        {
            let session2 =
                Session::new(&session_config(&prof, prof.join("cache"))).expect("s_dur2");
            configure_yt_dlp(&session2, &yt_dlp);
            open_and_play(&session2, dur_url);
            let fresh_snap =
                wait_snapshot(&session2, Duration::from_secs(8), |s| s.duration.is_some());
            assert_ne!(
                replay_query(&session2).active_source_state,
                ReplayCacheSourceState::PlayingCached,
                "fresh session must not serve rejected duration-mismatched file"
            );
            assert!(fresh_snap.duration.unwrap_or(0.0) >= 25.0);
        }
    }

    // Part B: ENG-only cached file must not override requested JPN track on reopen or fresh session.
    {
        let prof = root.path().join("prof_aud");
        let aud_url = "https://www.youtube.com/watch?v=v3audmism11";
        {
            let session = Session::new(&session_config(&prof, prof.join("cache"))).expect("s_aud");
            configure_yt_dlp(&session, &yt_dlp);
            open_and_play(&session, aud_url);
            assert!(wait_until(Duration::from_secs(10), || {
                let _ = session.drain_events();
                !replay_query(&session).downloading
            }));
            let _ = session.dispatch(&Command::Close {});
            let _ = wait_snapshot(&session, Duration::from_secs(5), |s| {
                s.status == Status::Idle
            });
            assert!(matches!(
                session.dispatch(&Command::Open {
                    source: MediaSource {
                        kind: SourceKind::Url,
                        location: aud_url.to_owned(),
                        path_bytes: None,
                    },
                    resume_from: None,
                    audio_track: Some(2),
                    subtitle_track: None,
                }),
                DispatchResult::Accepted { .. }
            ));
            let reopened = unpause_when_loaded(&session);
            let selected_lang = reopened
                .tracks
                .iter()
                .find(|t| t.kind == TrackKind::Audio && t.selected)
                .and_then(|t| t.lang.as_deref());
            assert_eq!(
                selected_lang,
                Some("jpn"),
                "reopen requesting JPN audio must actually select jpn, not ENG-only cached file (tracks={:?})",
                reopened.tracks
            );
        }
        // Fresh process/Session on same profile requesting JPN track must also select jpn, not ENG-only cached file.
        {
            let session2 =
                Session::new(&session_config(&prof, prof.join("cache"))).expect("s_aud2");
            configure_yt_dlp(&session2, &yt_dlp);
            assert!(matches!(
                session2.dispatch(&Command::Open {
                    source: MediaSource {
                        kind: SourceKind::Url,
                        location: aud_url.to_owned(),
                        path_bytes: None,
                    },
                    resume_from: None,
                    audio_track: Some(2),
                    subtitle_track: None,
                }),
                DispatchResult::Accepted { .. }
            ));
            let fresh_reopened = unpause_when_loaded(&session2);
            let selected_lang = fresh_reopened
                .tracks
                .iter()
                .find(|t| t.kind == TrackKind::Audio && t.selected)
                .and_then(|t| t.lang.as_deref());
            assert_eq!(
                selected_lang,
                Some("jpn"),
                "fresh session requesting JPN audio must select jpn, not ENG-only cached file (tracks={:?})",
                fresh_reopened.tracks
            );
        }
    }
}

#[test]
fn v3_red_p1_4_second_pin_save_video_and_alias_never_reopen_broken_file() {
    let _guard = engine_lock();
    let fx = fixtures();
    let root = TestDir::new("v3_red_p1_4");
    let cache_dir = root.path().join("cache");
    let trunc_mp4 = root.path().join("trunc35.mp4");
    make_truncated_mdat_mp4(&fx.vod_1080p, &trunc_mp4, 35);

    let mut routes = HashMap::new();
    routes.insert("/1080p.mp4".to_owned(), fx.vod_1080p.clone());
    let server = RangeHttpServer::start(routes);

    let dl_log = root.path().join("dl.log");
    let yt_dlp = root.path().join("fake-yt-dlp");
    let script = format!(
        r#"#!/usr/bin/env bash
set -eu
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  echo '{{"id":"v3pinloop11","title":"Second Pin Loop Fixture","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"url":"{good_url}"}}'
  exit 0
fi
echo "download" >> "{dl_log}"
out="$paths/media.mp4"
cp "{trunc_vod}" "$out"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\tv3pinloop11\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
"#,
        good_url = server.url("/1080p.mp4"),
        dl_log = dl_log.display(),
        trunc_vod = trunc_mp4.display(),
    );
    write_executable(&yt_dlp, script);

    let session = Session::new(&session_config(root.path(), cache_dir.clone())).expect("session");
    configure_yt_dlp(&session, &yt_dlp);
    let url = "https://www.youtube.com/watch?v=v3pinloop11";
    open_and_play(&session, url);

    // Wait for Replay Cache to hold the broken 35%-mdat file before Save Video pins it.
    assert!(wait_until(Duration::from_secs(12), || {
        let _ = session.drain_events();
        let q = replay_query(&session);
        q.entry_count == 1 && !q.downloading
    }));

    let save_job_id = match session.dispatch(&Command::SaveVideo {
        action: SaveVideoAction::Prepare {
            source_url: None,
            title: None,
        },
    }) {
        DispatchResult::SaveVideo {
            result:
                SaveVideoActionResult::Prepared {
                    job_id,
                    from_cache: true,
                    ..
                },
        } => job_id,
        other => panic!("expected SaveVideo Prepared(from_cache=true), got {other:?}"),
    };

    // Wait for handoff commit, then trigger premature EOF fallback while Save Video STILL holds its pin.
    assert!(wait_until(Duration::from_secs(20), || {
        let _ = session.drain_events();
        replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
    }));
    let _ = session.dispatch(&Command::SetSpeed { speed: 2.5 });
    assert!(wait_until(Duration::from_secs(20), || {
        let _ = session.drain_events();
        session.snapshot().status == Status::Playing
            && replay_query(&session).active_source_state != ReplayCacheSourceState::PlayingCached
    }));

    // Reopen exact URL AND equivalent youtu.be alias while Save Video holds the 2nd pin.
    for reopen_url in [url, "https://youtu.be/v3pinloop11"] {
        let _ = session.dispatch(&Command::Close {});
        let _ = wait_snapshot(&session, Duration::from_secs(5), |s| {
            s.status == Status::Idle
        });
        open_and_play(&session, reopen_url);
        let snap = wait_snapshot(&session, Duration::from_secs(6), |s| {
            s.status == Status::Playing && s.time_pos.unwrap_or(0.0) >= 0.6
        });
        assert_eq!(snap.status, Status::Playing);
        assert_ne!(
            replay_query(&session).active_source_state,
            ReplayCacheSourceState::PlayingCached,
            "broken quarantined file must NEVER reopen via cached fallback while Save Video holds 2nd pin ({reopen_url})"
        );
    }

    let dl_count = fs::read_to_string(&dl_log)
        .map(|s| s.lines().count())
        .unwrap_or(0);
    assert_eq!(
        dl_count, 1,
        "quarantined URL/alias must not repeatedly trigger yt-dlp downloads"
    );

    // Release 2nd pin -> quarantined file must be cleaned from replay-cache/files.
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::DismissPicker {
                job_id: save_job_id,
                error: None,
            },
        }),
        DispatchResult::SaveVideo { .. }
    ));
    let files_dir = cache_dir.join("replay-cache").join("files");
    assert!(
        wait_until(Duration::from_secs(3), || {
            fs::read_dir(&files_dir)
                .map(|it| it.count() == 0)
                .unwrap_or(true)
        }),
        "quarantined file must be removed once last pin (Save Video) drops"
    );
}

#[test]
fn v3_red_policy_isolation_blocks_potoken_cookies_and_private_flip() {
    let _guard = engine_lock();
    let fx = fixtures();
    let root = TestDir::new("v3_red_policy");

    let mut routes = HashMap::new();
    routes.insert("/1080p.mp4".to_owned(), fx.vod_1080p.clone());
    let server = RangeHttpServer::start(routes);

    let yt_dlp = root.path().join("fake-yt-dlp");
    let script = format!(
        r#"#!/usr/bin/env bash
set -eu
url="${{@: -1}}"
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
vid="v3privwin11"
if [[ "$url" == *"v3potok1111"* ]]; then vid="v3potok1111"; fi
if [[ "$url" == *"v3cookie111"* ]]; then vid="v3cookie111"; fi
if [[ "$is_dump" == "1" ]]; then
  echo '{{"id":"'"$vid"'","title":"Policy Fixture","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"url":"{stream_url}"}}'
  exit 0
fi
out="$paths/media.mp4"
cp "{vod_file}" "$out"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\t%s\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n' "$vid"
"#,
        stream_url = server.url("/1080p.mp4"),
        vod_file = fx.vod_1080p.display(),
    );
    write_executable(&yt_dlp, script);

    // 1. Per-video PoToken isolation.
    {
        let sub = root.path().join("potok");
        let session = Session::new(&session_config(&sub, sub.join("cache"))).expect("s_po");
        configure_yt_dlp(&session, &yt_dlp);
        assert_eq!(
            session.dispatch(&Command::YoutubeAccess {
                action: YoutubeAccessAction::PoToken {
                    video_id: "v3potok1111".to_owned(),
                    visitor_data: None,
                    content_token: "po-tok-content".to_owned(),
                    session_token: None,
                    lifetime_seconds: 600,
                },
            }),
            DispatchResult::Applied {}
        );
        open_and_play(&session, "https://www.youtube.com/watch?v=v3potok1111");
        thread::sleep(Duration::from_secs(4));
        let _ = session.drain_events();
        let q = replay_query(&session);
        assert_eq!(
            q.entry_count, 0,
            "per-video PoToken open must never write to Replay Cache"
        );
        assert_ne!(q.active_source_state, ReplayCacheSourceState::PlayingCached);
    }

    // 2. Web-view / exported Cookies isolation.
    {
        let sub = root.path().join("cookies");
        let session = Session::new(&session_config(&sub, sub.join("cache"))).expect("s_ck");
        configure_yt_dlp(&session, &yt_dlp);
        assert_eq!(
            session.dispatch(&Command::YoutubeAccess {
                action: YoutubeAccessAction::Cookies {
                    cookies: vec![WebCookie {
                        name: "SID".to_owned(),
                        value: "secret-cookie".to_owned(),
                        domain: ".youtube.com".to_owned(),
                        path: "/".to_owned(),
                        secure: true,
                        http_only: true,
                        expires: None,
                    }],
                },
            }),
            DispatchResult::Applied {}
        );
        open_and_play(&session, "https://www.youtube.com/watch?v=v3cookie111");
        thread::sleep(Duration::from_secs(4));
        let _ = session.drain_events();
        let q = replay_query(&session);
        assert_eq!(
            q.entry_count, 0,
            "cookie-backed session must never write to Replay Cache"
        );
        assert_ne!(q.active_source_state, ReplayCacheSourceState::PlayingCached);
    }

    // 3. Switching Private ON must drop PlayingCached state and prevent cached view leakage.
    {
        let sub = root.path().join("priv_flip");
        let session = Session::new(&session_config(&sub, sub.join("cache"))).expect("s_priv");
        configure_yt_dlp(&session, &yt_dlp);
        open_and_play(&session, "https://www.youtube.com/watch?v=v3privwin11");
        assert!(wait_until(Duration::from_secs(12), || {
            let _ = session.drain_events();
            replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
        }));
        assert!(matches!(
            session.dispatch(&Command::History {
                action: HistoryAction::SetPrivate { enabled: true },
            }),
            DispatchResult::History { .. }
        ));
        let q = replay_query(&session);
        assert_eq!(
            q.active_source_state,
            ReplayCacheSourceState::ExcludedPrivate,
            "Private ON must immediately take precedence over PlayingCached in view()"
        );
    }
}

#[test]
fn v3_split_av_okpyt_handoff_zero_network_and_pcm() {
    let _guard = engine_lock();
    let root = TestDir::new("v3_split_av_okpyt");
    let cache_dir = root.path().join("cache");
    let pcm_path = root.path().join("split_pcm.raw");

    let video_only = root.path().join("video_only.mp4");
    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "smptebars=size=1920x1080:rate=24:duration=60",
        "-an",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-crf",
        "34",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "24",
        "-movflags",
        "+faststart",
        &video_only.to_string_lossy(),
    ]);
    let audio_only = root.path().join("audio_only.m4a");
    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=60",
        "-vn",
        "-c:a",
        "aac",
        "-b:a",
        "96k",
        "-movflags",
        "+faststart",
        &audio_only.to_string_lossy(),
    ]);
    let merged_av = root.path().join("merged.mp4");
    run_ffmpeg(&[
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-i",
        &video_only.to_string_lossy(),
        "-i",
        &audio_only.to_string_lossy(),
        "-c",
        "copy",
        "-movflags",
        "+faststart",
        &merged_av.to_string_lossy(),
    ]);

    let v_len = fs::metadata(&video_only).unwrap().len();
    let a_len = fs::metadata(&audio_only).unwrap().len();
    let video_only_path = video_only.clone();
    let audio_only_path = audio_only.clone();
    let mut routes = HashMap::new();
    routes.insert("/video.mp4".to_owned(), video_only);
    routes.insert("/audio.m4a".to_owned(), audio_only);
    let server = SplitTrackedHttpServer::start(routes);

    let dl_log = root.path().join("dl.log");
    let yt_dlp = root.path().join("fake-yt-dlp");
    let script = format!(
        r#"#!/usr/bin/env bash
set -eu
is_dump=0
has_keep_video=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--keep-video" ]]; then has_keep_video=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  cat <<JSON
{{"id":"v3splitav11","title":"Split AV okpyt Fixture","duration":60.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"availability":"public","is_live":false,"requested_formats":[{{"url":"{video_url}","ext":"mp4","vcodec":"avc1","acodec":"none","height":1080,"fps":24.0,"filesize":{v_len}}},{{"url":"{audio_url}","ext":"m4a","vcodec":"none","acodec":"mp4a","filesize":{a_len}}}]}}
JSON
  exit 0
fi
echo "dl" >> "{dl_log}"
out="$paths/media.mp4"
cp "{merged}" "$out"
if [[ "$has_keep_video" == "1" ]]; then
  cp "{v_only}" "$paths/media.f137.mp4"
  cp "{a_only}" "$paths/media.f140.m4a"
fi
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\tv3splitav11\t60.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
printf 'OKP-TRACKS\t["137","140"]\t["mp4","m4a"]\t["avc1","none"]\t["none","mp4a"]\n'
"#,
        video_url = server.url("/video.mp4"),
        audio_url = server.url("/audio.m4a"),
        v_len = v_len,
        a_len = a_len,
        dl_log = dl_log.display(),
        merged = merged_av.display(),
        v_only = video_only_path.display(),
        a_only = audio_only_path.display(),
    );
    write_executable(&yt_dlp, script);

    let yt_url = "https://www.youtube.com/watch?v=v3splitav11";
    {
        let session = Session::new_with_loopback_okpyt(&session_config_with_pcm(
            root.path(),
            cache_dir.clone(),
            &pcm_path,
        ))
        .expect("split okpyt session");
        configure_yt_dlp(&session, &yt_dlp);
        let initial_snap = open_and_play(&session, yt_url);
        let initial_track_count = initial_snap.tracks.len();
        let _ = session.dispatch(&Command::SetSpeed { speed: TEST_SPEED });
        let _ = session.drain_events();

        let mut transition_events = Vec::new();
        assert!(
            wait_until(Duration::from_secs(30), || {
                transition_events.extend(session.drain_events());
                let q = replay_query(&session);
                q.active_source_state == ReplayCacheSourceState::PlayingCached
                    && q.entry_count == 1
                    && session.snapshot().status == Status::Playing
            }),
            "expected split A/V okpyt:// playback to hand off to PlayingCached: replay={:?}, snap={:?}",
            replay_query(&session),
            session.snapshot()
        );
        transition_events.extend(session.drain_events());
        assert!(
            !transition_events.iter().any(|ev| matches!(
                ev,
                Event::SnapshotChanged { changes }
                    if changes.iter().any(|change| matches!(
                        change,
                        okp_session::protocol::SnapshotChange::Status {
                            value: Status::Opening | Status::Idle | Status::Ended
                        }
                    ))
            )),
            "split in-place swap must NOT trigger loadfile replace status reset: {transition_events:?}"
        );
        assert_eq!(
            session.snapshot().tracks.len(),
            initial_track_count,
            "split in-place swap must preserve Entry 1 track count continuously"
        );

        let v_pre = server.path_stats("/video.mp4");
        let a_pre = server.path_stats("/audio.m4a");
        assert!(
            v_pre.reqs > 0 && a_pre.reqs > 0,
            "both /video.mp4 ({v_pre:?}) and /audio.m4a ({a_pre:?}) must stream through okpyt:// split transport"
        );
        assert_eq!(v_pre.unbounded, 0, "video okpyt:// must use bounded ranges");
        assert_eq!(a_pre.unbounded, 0, "audio okpyt:// must use bounded ranges");

        let pcm_at_commit = pcm_non_zero_samples(&pcm_path);
        assert!(
            pcm_at_commit > 0,
            "split A/V okpyt:// must emit real audio PCM"
        );

        // Continuing playback + bidirectional seek + replay after commit must issue zero network requests and zero bytes.
        assert!(
            wait_until(Duration::from_secs(8), || {
                let _ = session.drain_events();
                pcm_non_zero_samples(&pcm_path) > pcm_at_commit
            }),
            "PCM must remain continuous immediately after split in-place swap"
        );
        let _ = session.dispatch(&Command::Seek {
            seconds: 18.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        });
        let fwd = wait_snapshot(&session, Duration::from_secs(10), |s| {
            s.status == Status::Playing && s.time_pos.unwrap_or(0.0) >= 17.5
        });
        assert!(
            fwd.time_pos.unwrap_or(0.0) >= 17.5,
            "forward seek after split handoff failed: fwd={fwd:?}, replay={:?}",
            replay_query(&session)
        );

        let _ = session.dispatch(&Command::Seek {
            seconds: 4.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        });
        let back = wait_snapshot(&session, Duration::from_secs(10), |s| {
            s.status == Status::Playing
                && s.time_pos.unwrap_or(99.0) >= 3.5
                && s.time_pos.unwrap_or(99.0) < 10.0
        });
        assert!(back.time_pos.unwrap_or(99.0) < 10.0);

        let _ = session.dispatch(&Command::Seek {
            seconds: 0.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        });
        let rep = wait_snapshot(&session, Duration::from_secs(10), |s| {
            s.status == Status::Playing && s.time_pos.unwrap_or(99.0) <= 3.0
        });
        assert!(rep.time_pos.unwrap_or(99.0) <= 3.0);
        assert_eq!(server.path_stats("/video.mp4").reqs, v_pre.reqs);
        assert_eq!(server.path_stats("/video.mp4").bytes, v_pre.bytes);
        assert_eq!(server.path_stats("/audio.m4a").reqs, a_pre.reqs);
        assert_eq!(server.path_stats("/audio.m4a").bytes, a_pre.bytes);

        // Same-session reopen from History/URL must stay offline.
        let _ = session.dispatch(&Command::Close {});
        let _ = wait_snapshot(&session, Duration::from_secs(10), |s| {
            s.status == Status::Idle
        });
        open_and_play(&session, yt_url);
        assert!(wait_until(Duration::from_secs(15), || {
            let _ = session.drain_events();
            replay_query(&session).active_source_state == ReplayCacheSourceState::PlayingCached
                && session.snapshot().status == Status::Playing
                && session.snapshot().time_pos.unwrap_or(0.0) >= 0.8
        }));
        assert_eq!(server.path_stats("/video.mp4").reqs, v_pre.reqs);
        assert_eq!(server.path_stats("/audio.m4a").reqs, a_pre.reqs);
        let pcm_reopen_1 = pcm_non_zero_samples(&pcm_path);
        assert!(
            pcm_reopen_1 > 0,
            "same-session local replay must emit non-zero PCM audio"
        );
        assert!(
            wait_until(Duration::from_secs(8), || {
                let _ = session.drain_events();
                pcm_non_zero_samples(&pcm_path) > pcm_reopen_1
            }),
            "PCM audio must continue advancing on local replay"
        );
    }

    // Fresh process / Session restart must open directly from local cache with zero HTTP requests.
    let v_before_restart = server.path_stats("/video.mp4").reqs;
    let a_before_restart = server.path_stats("/audio.m4a").reqs;
    {
        let pcm_restart = root.path().join("restart_pcm.raw");
        let session2 = Session::new_with_loopback_okpyt(&session_config_with_pcm(
            root.path(),
            cache_dir,
            &pcm_restart,
        ))
        .expect("fresh split okpyt restart");
        configure_yt_dlp(&session2, &yt_dlp);
        open_and_play(&session2, yt_url);
        assert!(wait_until(Duration::from_secs(15), || {
            let _ = session2.drain_events();
            replay_query(&session2).active_source_state == ReplayCacheSourceState::PlayingCached
                && session2.snapshot().status == Status::Playing
                && session2.snapshot().time_pos.unwrap_or(0.0) >= 1.0
        }));
        assert_eq!(server.path_stats("/video.mp4").reqs, v_before_restart);
        assert_eq!(server.path_stats("/audio.m4a").reqs, a_before_restart);
        assert!(
            wait_until(Duration::from_secs(8), || {
                let _ = session2.drain_events();
                pcm_non_zero_samples(&pcm_restart) > 0
            }),
            "fresh restart from local cache must emit non-zero PCM audio: snap={:?}",
            session2.snapshot()
        );
    }
    assert_eq!(
        fs::read_to_string(&dl_log)
            .map(|s| s.lines().count())
            .unwrap_or(0),
        1
    );
}

#[test]
fn v3_switching_queued_seek_retiring_403_toctou_and_policy_races() {
    use okp_session::protocol::SubtitleAction;

    let _guard = engine_lock();
    let fx = fixtures();

    // 1. Retiring-URI late 403 ignored + paused handoff >=500ms settle + A-B loop + secondary sub + CancelDownload + Private flip.
    {
        let root = TestDir::new("v3_races_sub1");
        let cache_dir = root.path().join("cache");
        let mut routes = HashMap::new();
        routes.insert("/stream1080.mp4".to_owned(), fx.vod_1080p.clone());
        let server = SplitTrackedHttpServer::start(routes);
        let vod_len = fs::metadata(&fx.vod_1080p).unwrap().len();
        let resolve_log = root.path().join("resolves.log");
        let srt2_path = root.path().join("sec.srt");
        fs::write(
            &srt2_path,
            "1\n00:00:00,000 --> 00:00:25,000\nSecondary Track\n",
        )
        .unwrap();

        let gate = root.path().join("allow_dl");
        let yt_dlp = root.path().join("fake-yt-dlp");
        let script = format!(
            r#"#!/usr/bin/env bash
set -eu
is_dump=0
is_flat=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--flat-playlist" ]]; then is_flat=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  if [[ "$is_flat" == "0" ]]; then echo "resolve" >> "{resolve_log}"; fi
  echo '{{"id":"v3race11111","title":"Race Fixture","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"filesize":{vod_len},"availability":"public","is_live":false,"url":"{stream_url}"}}'
  exit 0
fi
for _ in $(seq 1 1200); do
  if [[ -f "{gate}" ]]; then break; fi
  sleep 0.05
done
out="$paths/media.mp4"
cp "{vod}" "$out"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\tv3race11111\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
"#,
            resolve_log = resolve_log.display(),
            vod_len = vod_len,
            stream_url = server.url("/stream1080.mp4"),
            gate = gate.display(),
            vod = fx.vod_1080p.display(),
        );
        write_executable(&yt_dlp, script);

        let session =
            Session::new_with_loopback_okpyt(&session_config(root.path(), cache_dir.clone()))
                .expect("race session");
        configure_yt_dlp(&session, &yt_dlp);
        open_and_play(&session, "https://www.youtube.com/watch?v=v3race11111");
        let _ = wait_snapshot(&session, Duration::from_secs(8), |s| {
            s.status == Status::Playing && s.time_pos.unwrap_or(0.0) >= 1.0
        });

        // Add primary + secondary SRTs and set A-B loop A while paused past 500ms settle.
        let _ = session.dispatch(&Command::AddSubtitle {
            path: fx.srt_path.to_string_lossy().into_owned(),
        });
        let _ = session.dispatch(&Command::AddSubtitle {
            path: srt2_path.to_string_lossy().into_owned(),
        });
        let with_subs = wait_snapshot(&session, Duration::from_secs(6), |s| {
            s.tracks
                .iter()
                .filter(|t| t.kind == TrackKind::Subtitle)
                .count()
                >= 2
        });
        let sub_ids: Vec<i64> = with_subs
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Subtitle)
            .map(|t| t.id)
            .collect();
        let _ = session.dispatch(&Command::SelectTrack {
            kind: TrackKind::Subtitle,
            id: Some(sub_ids[0]),
        });
        let _ = session.dispatch(&Command::Subtitles {
            action: SubtitleAction::SelectSecondary {
                id: Some(sub_ids[1]),
            },
        });
        let _ = session.dispatch(&Command::SeekDetails {
            action: SeekDetailsAction::ToggleAbLoop {},
        });
        let _ = session.dispatch(&Command::Seek {
            seconds: 3.0,
            mode: SeekMode::Absolute,
            precision: SeekPrecision::Exact,
        });
        thread::sleep(Duration::from_millis(250));
        // The player takes up a copy again only while the film plays: one it gave way with, or
        // whose finished file a busy machine did not get to check in time. So the film is
        // paused over a copy that downloads, and plays on for another try if that one ends
        // without an entry; waiting longer in the pause would never bring one (#1615).
        let mut attempts = 0;
        loop {
            attempts += 1;
            assert!(
                wait_until(Duration::from_secs(25), || {
                    let _ = session.drain_events();
                    if !replay_query(&session).downloading {
                        return false;
                    }
                    thread::sleep(Duration::from_millis(250));
                    let _ = session.drain_events();
                    replay_query(&session).downloading
                }),
                "expected background download {attempts} to stay active before pausing: replay={:?}, snap={:?}",
                replay_query(&session),
                session.snapshot()
            );
            let _ = session.dispatch(&Command::SetPaused { paused: true });
            thread::sleep(Duration::from_millis(650));

            // Arm refusal on /stream1080.mp4 just before releasing cache download so any late 403 on retiring okpyt:// URI is exercised,
            // and dispatch a transition-window Seek right as entry_count == 1 publishes before PlayingCached settles.
            fs::write(&gate, b"go").expect("release race dl");
            let mut cache = replay_query(&session);
            assert!(
                wait_until(Duration::from_secs(20), || {
                    let _ = session.drain_events();
                    cache = replay_query(&session);
                    cache.entry_count == 1 || !cache.downloading
                }),
                "expected download {attempts} to end during the pause: {cache:?}"
            );
            if cache.entry_count == 1 {
                break;
            }
            assert!(
                attempts < 3,
                "expected cache entry_count == 1 during handoff transition: {cache:?}"
            );
            fs::remove_file(&gate).expect("hold the next race dl");
            let _ = session.dispatch(&Command::SetPaused { paused: false });
        }
        let transition_seek_req = match session.dispatch(&Command::Seek {
            seconds: 1.0,
            mode: SeekMode::Relative,
            precision: SeekPrecision::Exact,
        }) {
            DispatchResult::Accepted { request_id } => request_id,
            other => panic!("expected Accepted transition seek, got {other:?}"),
        };
        let mut race_events = Vec::new();
        assert!(
            wait_until(Duration::from_secs(20), || {
                race_events.extend(session.drain_events());
                let q = replay_query(&session);
                if q.active_source_state == ReplayCacheSourceState::PlayingCached {
                    server.refuse_path("/stream1080.mp4");
                    true
                } else {
                    false
                }
            }),
            "expected paused handoff commit"
        );
        // A slow runner can let the stream outrun its fetched prefix before the
        // commit; the premature-EOF recovery then resolves once more. Only a
        // resolve after the commit would come from the retiring URI's late 403.
        let resolves_at_commit = fs::read_to_string(&resolve_log)
            .map(|s| s.lines().count())
            .unwrap_or(0);
        // Dispatch queued relative seek around/after commit; must succeed without stale request_id Error.
        let seek_req = match session.dispatch(&Command::Seek {
            seconds: 2.0,
            mode: SeekMode::Relative,
            precision: SeekPrecision::Exact,
        }) {
            DispatchResult::Accepted { request_id } => request_id,
            other => panic!("expected Accepted seek, got {other:?}"),
        };
        assert!(
            wait_until(Duration::from_secs(12), || {
                race_events.extend(session.drain_events());
                let s = session.snapshot();
                s.status == Status::Paused && s.time_pos.unwrap_or(0.0) >= 5.0
            }),
            "expected transition + post-commit seeks to advance paused time_pos >= 5.0"
        );
        race_events.extend(session.drain_events());
        let post = session.snapshot();
        let errors: Vec<_> = race_events
            .into_iter()
            .filter(|e| {
                matches!(
                    e,
                    Event::Error {
                        request_id: Some(id),
                        ..
                    } if *id == seek_req || *id == transition_seek_req
                )
            })
            .collect();
        assert!(
            errors.is_empty(),
            "transition and post-commit seeks must not fail: {errors:?}"
        );
        assert_eq!(post.status, Status::Paused);
        assert!(
            seek_ab_loop_a(&session).is_some(),
            "A-B loop point A must survive paused handoff"
        );
        assert!(
            post.tracks
                .iter()
                .any(|t| t.kind == TrackKind::Subtitle && t.selected)
        );
        assert_eq!(
            fs::read_to_string(&resolve_log)
                .map(|s| s.lines().count())
                .unwrap_or(0),
            resolves_at_commit,
            "late 403 on retiring okpyt:// must never force re-resolve after commit"
        );

        // Private ON -> CancelDownload / Private OFF toggles leave PlayingCached cleanly suppressed when Private.
        let _ = session.dispatch(&Command::History {
            action: HistoryAction::SetPrivate { enabled: true },
        });
        assert_eq!(
            replay_query(&session).active_source_state,
            ReplayCacheSourceState::ExcludedPrivate
        );
        let _ = session.dispatch(&Command::History {
            action: HistoryAction::SetPrivate { enabled: false },
        });
    }

    // 2. TOCTOU symlink swap before reopen must reject decoy symlink and fall back to online stream.
    {
        let root = TestDir::new("v3_toctou_sym");
        let cache_dir = root.path().join("cache");
        let mut routes = HashMap::new();
        routes.insert("/good.mp4".to_owned(), fx.vod_1080p.clone());
        let server = SplitTrackedHttpServer::start(routes);
        let vod_len = fs::metadata(&fx.vod_1080p).unwrap().len();
        let block_dl = root.path().join("block_dl");
        let yt_dlp = root.path().join("fake-yt-dlp");
        let script = format!(
            r#"#!/usr/bin/env bash
set -eu
is_dump=0
paths=""
for ((i=1; i<=$#; i++)); do
  if [[ "${{!i}}" == "--dump-single-json" ]]; then is_dump=1; fi
  if [[ "${{!i}}" == "--paths" ]]; then next=$((i+1)); paths="${{!next}}"; fi
done
if [[ "$is_dump" == "1" ]]; then
  echo '{{"id":"v3sym111111","title":"Symlink TOCTOU Fixture","duration":30.0,"height":1080,"vcodec":"avc1","acodec":"mp4a","fps":24.0,"filesize":{vod_len},"availability":"public","is_live":false,"url":"{stream_url}"}}'
  exit 0
fi
if [[ -f "{block_dl}" ]]; then
  for _ in $(seq 1 400); do
    if [[ ! -f "{block_dl}" ]]; then break; fi
    sleep 0.05
  done
  exit 1
fi
out="$paths/media.mp4"
cp "{vod}" "$out"
printf 'OKP-OUTPUT\t"%s"\n' "$out"
printf 'OKP-META\tv3sym111111\t30.0\t1080\tavc1\tmp4a\t24.0\tpublic\tfalse\tnot_live\tnone\n'
"#,
            vod_len = vod_len,
            stream_url = server.url("/good.mp4"),
            block_dl = block_dl.display(),
            vod = fx.vod_1080p.display(),
        );
        write_executable(&yt_dlp, script);

        let url = "https://www.youtube.com/watch?v=v3sym111111";
        {
            let s1 =
                Session::new_with_loopback_okpyt(&session_config(root.path(), cache_dir.clone()))
                    .expect("s1");
            configure_yt_dlp(&s1, &yt_dlp);
            open_and_play(&s1, url);
            assert!(wait_until(Duration::from_secs(30), || {
                let _ = s1.drain_events();
                replay_query(&s1).active_source_state == ReplayCacheSourceState::PlayingCached
            }));
        }
        let files_dir = cache_dir.join("replay-cache/files");
        let cached_file = fs::read_dir(&files_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.is_file())
            .expect("cached file present");
        fs::remove_file(&cached_file).unwrap();
        std::os::unix::fs::symlink(&fx.vod_360p, &cached_file).expect("replace with symlink decoy");

        // Hold background re-download during s2 so a fast fresh download cannot
        // legitimately promote to PlayingCached before we assert the symlink decoy
        // itself was rejected and streamed online.
        fs::write(&block_dl, b"hold").expect("block re-download during s2");
        let reqs_before_s2 = server.path_stats("/good.mp4").reqs;
        let s2 =
            Session::new_with_loopback_okpyt(&session_config(root.path(), cache_dir)).expect("s2");
        configure_yt_dlp(&s2, &yt_dlp);
        open_and_play(&s2, url);
        let snap = wait_snapshot(&s2, Duration::from_secs(10), |s| {
            s.status == Status::Playing && s.time_pos.unwrap_or(0.0) >= 0.5 && s.video.is_some()
        });
        assert_ne!(
            replay_query(&s2).active_source_state,
            ReplayCacheSourceState::PlayingCached,
            "symlinked decoy must never be played as PlayingCached"
        );
        assert!(
            !cached_file
                .symlink_metadata()
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
            "symlinked decoy must be purged on rejection"
        );
        assert_eq!(snap.video.as_ref().map(|v| v.height), Some(1080));
        assert!(server.path_stats("/good.mp4").reqs > reqs_before_s2);
    }
}
