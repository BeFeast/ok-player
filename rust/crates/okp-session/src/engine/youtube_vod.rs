//! Real headless libmpv, with independently paced seekable video and audio.
use super::*;
use okp_core::app::{AppIdentity, Platform};
use okp_core::url_resolver::parse_yt_dlp_json;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, mpsc};
use std::thread;
use std::time::Duration;

const VIDEO: usize = (160 * 90 * 3 / 2 + 6) * 20;
const AUDIO: usize = 48000 * 4;
const LEN: usize = 45;
const INTERRUPTION: Duration = Duration::from_millis(1350);
// Wall-clock budgets for the real-mpv tests. They run beside hundreds of other
// tests, so they only catch a gross regression; the structural assertions next
// to them carry the precise invariant. A loaded runner has taken 2.6 s for a
// bounded cold start, about as long as a throttled one, and a warm reopen that
// waits for one read-ahead request takes as long as a cold one, so these
// budgets do not try to tell them apart: request counts and offsets do.
const MOTION_BUDGET_MS: u128 = 5_000;
const MOTION_GAP_BUDGET_MS: u128 = 1_000;
// The hung fixture keeps each body open for up to 15 s, so an abort that waits
// on the network instead of cancelling it takes far longer than this.
const HUNG_ABORT_BUDGET_MS: u128 = 3_000;

// The warm cache of okpyt streams is process-global and LRU-bounded (entries
// and bytes). Every split VOD test here inserts into it when it closes, so a
// parallel test can evict a warm entry between a Close and the reopen that
// should hit it. The warm reopen test holds this lock exclusively; the other
// stream tests share it and still run in parallel with each other.
static WARM_CACHE_USERS: RwLock<()> = RwLock::new(());

fn shares_warm_cache() -> RwLockReadGuard<'static, ()> {
    WARM_CACHE_USERS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
}

fn owns_warm_cache() -> RwLockWriteGuard<'static, ()> {
    WARM_CACHE_USERS
        .write()
        .unwrap_or_else(PoisonError::into_inner)
}

fn video() -> Vec<u8> {
    let mut video = b"YUV4MPEG2 W160 H90 F20:1 Ip A1:1 C420jpeg\n".to_vec();
    let mut frame = b"FRAME\n".to_vec();
    frame.resize(VIDEO / 20, 128);
    video.extend(frame.repeat(LEN * 20));
    video
}

fn audio() -> Vec<u8> {
    let len = (AUDIO * LEN) as u32;
    let mut wav = b"RIFF".to_vec();
    wav.extend((len + 36).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    wav.extend(48000u32.to_le_bytes());
    wav.extend((AUDIO as u32).to_le_bytes());
    wav.extend(b"\x04\0\x10\0data");
    wav.extend(len.to_le_bytes());
    wav.resize(44 + len as usize, 0);
    wav
}

// The first 800 ms are immediately available. Interrupt only video at startup
// and only audio after a remote seek, then deliver at 2.5x real time.
fn respond(
    mut conn: TcpStream,
    video: &[u8],
    audio: &[u8],
    ranges: &AtomicUsize,
    gates: &[OnceLock<Instant>; 3],
    stop: &AtomicBool,
) -> std::io::Result<()> {
    // Darwin inherits O_NONBLOCK from the listener. The handler uses blocking I/O.
    conn.set_nonblocking(false)?;
    conn.set_write_timeout(Some(Duration::from_secs(1)))?;
    conn.set_read_timeout(Some(Duration::from_secs(1)))?;
    let mut lines = BufReader::new(&conn).lines();
    let Some(Ok(line)) = lines.next() else {
        return Ok(());
    };
    // Signed URLs can contain both EDL and mpv option delimiters.
    assert!(line.contains(";more "), "truncated resource name");
    let (bytes, rate, mime) = if line.starts_with("GET /v.") {
        (video, VIDEO, "video/x-raw-yuv")
    } else {
        (audio, AUDIO, "audio/wav")
    };
    let mut offset = 0;
    let mut agent = false;
    for line in lines {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("User-Agent") && value.trim() == "OKP-Fixture" {
                agent = true;
            } else if name.trim().eq_ignore_ascii_case("Range")
                && let Some((start, _)) = value
                    .trim()
                    .strip_prefix("bytes=")
                    .and_then(|r| r.split_once('-'))
            {
                offset = start.parse::<usize>().unwrap();
            }
        }
    }
    assert!(agent, "the resolver agent must reach both tracks");
    if offset >= bytes.len() {
        return Ok(());
    }
    let distant = offset > rate * 15;
    if distant {
        ranges.fetch_or(if rate == VIDEO { 1 } else { 2 }, Ordering::Relaxed);
    }
    write!(
        conn,
        "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {offset}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len() - 1,
        bytes.len(),
        bytes.len() - offset
    )?;
    let body = &bytes[offset..];
    // libavformat probes several seconds of WAV at open.
    // The stall belongs to the media interval, not to a TCP connection.
    // A resumed request cannot collect a fresh 800 ms burst or reset the delay.
    let gate = match (rate, distant) {
        (VIDEO, false) => Some((0, &gates[0])),
        (AUDIO, true) if offset > AUDIO * 34 => Some((39, &gates[2])),
        (AUDIO, true) => Some((28, &gates[1])),
        _ => None,
    };
    let burst = gate.map_or(rate * 6, |(target, _)| {
        (target * rate + rate * 8 / 10).saturating_sub(offset)
    });
    let (head, mut tail) = body.split_at(burst.min(body.len()));
    conn.write_all(head)?;
    if let Some((_, gate)) = gate {
        let until = gate.get_or_init(|| Instant::now() + INTERRUPTION);
        thread::sleep(until.saturating_duration_since(Instant::now()));
        // Refill once the gate opens. A delay in a later paced write should
        // not interrupt playback while the test observes the recovery.
        let (refill, rest) = tail.split_at((rate * 5).min(tail.len()));
        conn.write_all(refill)?;
        tail = rest;
    }
    for chunk in tail.chunks(rate / 10) {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        conn.write_all(chunk)?;
        thread::sleep(Duration::from_millis(40));
    }
    Ok(())
}

fn seek(engine: &MpvEngine, seconds: f64) {
    engine
        .forward(
            &Command::Seek {
                seconds,
                mode: SeekMode::Absolute,
                precision: SeekPrecision::Exact,
            },
            1,
        )
        .unwrap();
}

// Record actual clock movement as well as paused-for-cache. An external
// audio starvation can stop the clock without ever changing that property.
fn playback(engine: &MpvEngine, target: f64, start: Instant, gate: &OnceLock<Instant>) -> bool {
    let mut first = None;
    let mut prebuffer = false;
    // A loaded runner can finish opening only after the fixture released the
    // track. Buffering is required only when the player sat at the target
    // while the track was still held back.
    let mut held = false;
    let mut seen_at_target_before_release = false;
    let mut rebuffer = false;
    let mut prev = target;
    let mut last = 0;
    let mut gap = 0;
    let mut last_poll = 0;
    let mut poll_gap = 0;
    loop {
        let obs = engine.observe();
        let elapsed = start.elapsed().as_millis();
        poll_gap = poll_gap.max(elapsed - last_poll);
        last_poll = elapsed;
        assert!(
            elapsed < 10000,
            "timeout playing from {target}, last position {prev}"
        );
        assert!(!obs.playback.paused);
        if let Some(t) = obs.playback.time_pos.filter(|t| *t >= target - 0.05) {
            if first.is_none() && t < target + 0.1 {
                prebuffer |= obs.buffering;
                let before_release = gate
                    .get()
                    .is_some_and(|until| Instant::now() + Duration::from_millis(200) < *until);
                held |= before_release && seen_at_target_before_release;
                seen_at_target_before_release |= before_release;
            }
            if t >= target + 0.1 {
                if first.is_some() && t > prev {
                    gap = gap.max(elapsed - last);
                }
                if t > prev {
                    last = elapsed;
                }
                if first.is_none() {
                    let until = gate
                        .get()
                        .expect("the fixture must interrupt the expected track");
                    assert!(
                        Instant::now() >= *until,
                        "clock advanced before release at {target}"
                    );
                }
                first.get_or_insert(elapsed);
                rebuffer |= obs.buffering;
            }
            prev = t;
            if t >= target + 1.6 {
                assert!(obs.video.is_some() && obs.playback.seekable == Some(true));
                assert!(
                    obs.tracks
                        .iter()
                        .any(|track| track.selected && track.kind == okp_mpv::TrackKind::Audio)
                );
                let first = first.unwrap();
                eprintln!(
                    "target={target} first_100ms={first} finish_ms={elapsed} max_gap_ms={gap} max_poll_ms={poll_gap} held={held} prebuffer={prebuffer} rebuffer={rebuffer}"
                );
                return first >= INTERRUPTION.as_millis() && (prebuffer || !held) && !rebuffer;
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn split_vod_waits_for_video_at_open_and_audio_on_an_uncached_seek() {
    let _warm_cache = shares_warm_cache();
    let root = tempfile::tempdir().unwrap();
    let config = SessionConfig {
        schema_version: crate::protocol::SCHEMA_VERSION,
        app: AppIdentity {
            name: "Test".into(),
            platform: Platform::Linux,
        },
        data_dir: root.path().into(),
        config_dir: root.path().into(),
        cache_dir: root.path().into(),
        hwdec: None,
        mpv_options: vec![],
        shell_commands: vec![],
    };
    let options = [("vo".into(), "null".into()), ("ao".into(), "null".into())];
    let engine = MpvEngine::new(&config, "no", &options).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let page = parse_yt_dlp_json(
        &format!(
            r#"{{"duration":45,"http_headers":{{"User-Agent":"OKP-Fixture"}},"requested_formats":[
            {{"url":"http://{addr}/v.y4m?a=1,b=2;more","vcodec":"rawvideo","acodec":"none"}},
            {{"url":"http://{addr}/a.wav?a=3,b=4;more","vcodec":"none","acodec":"pcm_s16le"}}
        ]}}"#
        ),
        "https://youtu.be/fixture0001",
    )
    .unwrap();
    let video = video();
    let audio = audio();
    let stop = AtomicBool::new(false);
    let ranges = AtomicUsize::new(0);
    let gates = [const { OnceLock::new() }; 3];
    listener.set_nonblocking(true).unwrap();
    thread::scope(|scope| {
        let (done, quit) = mpsc::channel::<()>();
        let stop = &stop;
        let ranges = &ranges;
        let gates = &gates;
        let video = &video;
        let audio = &audio;
        scope.spawn(move || {
            while quit.try_recv() == Err(mpsc::TryRecvError::Empty) {
                if let Ok((conn, _)) = listener.accept() {
                    scope.spawn(move || {
                        let _ = respond(conn, video, audio, ranges, gates, stop);
                    });
                } else {
                    thread::sleep(Duration::from_millis(3));
                }
            }
            stop.store(true, Ordering::Relaxed);
        });
        eprintln!("runtime={:?}", engine.mpv_version);
        let start = Instant::now();
        engine.forward_resolved_url(&page, None, false).unwrap();
        let started = playback(&engine, 0., start, &gates[0]);
        assert_eq!(ranges.load(Ordering::Relaxed), 0);
        let start = Instant::now();
        seek(&engine, 28.);
        let sought = playback(&engine, 28., start, &gates[1]);
        assert_eq!(ranges.load(Ordering::Relaxed), 3, "both streams must seek");
        engine
            .forward(&Command::SetPaused { paused: true }, 2)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        while !engine.observe().playback.paused {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        seek(&engine, 39.);
        loop {
            let obs = engine.observe();
            assert!(obs.playback.paused);
            if obs.playback.time_pos.is_some_and(|t| (t - 39.).abs() < 0.1)
                && obs.playback.cache_duration.is_some_and(|s| s >= 1.5)
                && !obs.buffering
            {
                break;
            }
            assert!(Instant::now() < deadline, "paused seek must refill");
            thread::sleep(Duration::from_millis(10));
        }
        let start = Instant::now();
        engine
            .forward(&Command::SetPaused { paused: false }, 3)
            .unwrap();
        while engine.observe().playback.time_pos.is_none_or(|t| t < 39.1) {
            assert!(start.elapsed() < Duration::from_secs(4));
            thread::sleep(Duration::from_millis(10));
        }
        eprintln!(
            "paused_seek=ok warm_resume_100ms={}",
            start.elapsed().as_millis()
        );
        drop(done);
        assert!(started && sought, "start={started} seek={sought}");
    });
}

fn respond_cdn_physics(
    mut conn: TcpStream,
    video: &[u8],
    audio: &[u8],
    bounded_reqs: &AtomicUsize,
    unbounded_reqs: &AtomicUsize,
    stop: &AtomicBool,
) -> std::io::Result<()> {
    // A nonblocking read between keep-alive requests is not an EOF.
    conn.set_nonblocking(false)?;
    conn.set_write_timeout(Some(Duration::from_secs(2)))?;
    conn.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut reader = BufReader::new(conn.try_clone()?);
    while !stop.load(Ordering::Acquire) {
        let mut request_line = String::new();
        match reader.read_line(&mut request_line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let (bytes, mime) = if request_line.starts_with("GET /v.") {
            (video, "video/x-raw-yuv")
        } else {
            (audio, "audio/wav")
        };
        let mut start = 0usize;
        let mut end_opt: Option<usize> = None;
        let mut close_conn = false;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                break;
            }
            if let Some((name, value)) = trimmed.split_once(':') {
                if name.trim().eq_ignore_ascii_case("Range")
                    && let Some((s, e)) = value
                        .trim()
                        .strip_prefix("bytes=")
                        .and_then(|r| r.split_once('-'))
                {
                    start = s.parse::<usize>().unwrap_or(0);
                    end_opt = e.parse::<usize>().ok();
                } else if name.trim().eq_ignore_ascii_case("Connection")
                    && value.trim().eq_ignore_ascii_case("close")
                {
                    close_conn = true;
                }
            }
        }
        if start >= bytes.len() {
            let _ = write!(
                conn,
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\n\r\n",
                bytes.len()
            );
            continue;
        }
        let is_bounded = end_opt.is_some_and(|e| e >= start && e - start < 4 * 1024 * 1024 + 1024);
        let end = end_opt.unwrap_or(bytes.len() - 1).min(bytes.len() - 1);
        let body = &bytes[start..=end];
        if is_bounded {
            bounded_reqs.fetch_add(1, Ordering::AcqRel);
            thread::sleep(Duration::from_millis(10));
            write!(
                conn,
                "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                bytes.len(),
                body.len()
            )?;
            conn.write_all(body)?;
            if close_conn {
                break;
            }
        } else {
            // Simulate YouTube CDN's real-time pacing on unbounded Range requests (~280 KiB/s).
            unbounded_reqs.fetch_add(1, Ordering::AcqRel);
            thread::sleep(Duration::from_millis(25));
            write!(
                conn,
                "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len(),
                body.len()
            )?;
            for chunk in body.chunks(28 * 1024) {
                if stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                conn.write_all(chunk)?;
                thread::sleep(Duration::from_millis(100));
            }
            break;
        }
    }
    Ok(())
}

/// Two looks further apart than this were kept apart by the machine and not by the player.
const LOOKS_APART: Duration = Duration::from_millis(100);

/// Wait for playback at `target`, asked for at `since`. Returns when it began, and for how long
/// the clock was seen to stand still after that.
fn await_motion(engine: &MpvEngine, target: f64, since: Instant) -> (u128, u128) {
    let mut first_ms = None;
    let mut prev = target;
    let mut looked = since;
    let mut away = Duration::ZERO;
    let mut still = Duration::ZERO;
    let mut max_gap = Duration::ZERO;
    loop {
        // Read before the position, which is then never older than the clock says.
        let now = Instant::now();
        let apart = now - looked;
        looked = now;
        if apart > LOOKS_APART {
            away += apart;
        }
        let obs = engine.observe();
        let elapsed = (now - since).as_millis();
        assert!(elapsed < 10_000, "timeout awaiting motion near {target}");
        // Only while nobody looked can the player have gone further than the look finds it.
        let furthest = target + 2.0 + away.as_secs_f64();
        let position = obs
            .playback
            .time_pos
            .filter(|t| (target - 0.35..=furthest).contains(t));
        if let Some(first) = first_ms {
            if let Some(t) = position.filter(|t| *t > prev) {
                prev = t;
                still = Duration::ZERO;
            } else if apart <= LOOKS_APART {
                still += apart;
                max_gap = max_gap.max(still);
            }
            if position.is_some_and(|t| t >= target + 0.45) && !obs.buffering {
                return (first, max_gap.as_millis());
            }
        } else if let Some(t) = position.filter(|t| *t >= target + 0.04 && !obs.buffering) {
            first_ms = Some(elapsed);
            prev = t;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn split_vod_bounded_ranges_eliminate_cdn_throttle_and_keep_seeks_fast() {
    let _warm_cache = shares_warm_cache();
    let root = tempfile::tempdir().unwrap();
    let config = SessionConfig {
        schema_version: crate::protocol::SCHEMA_VERSION,
        app: AppIdentity {
            name: "Test".into(),
            platform: Platform::Linux,
        },
        data_dir: root.path().into(),
        config_dir: root.path().into(),
        cache_dir: root.path().into(),
        hwdec: None,
        mpv_options: vec![],
        shell_commands: vec![],
    };
    let options = [("vo".into(), "null".into()), ("ao".into(), "null".into())];
    let engine = MpvEngine::new(&config, "no", &options).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let video = video();
    let audio = audio();
    let page = parse_yt_dlp_json(
        &format!(
            r#"{{"duration":45,"http_headers":{{"User-Agent":"OKP-Fixture"}},"requested_formats":[
            {{"url":"http://{addr}/v.y4m?id=cdn","vcodec":"rawvideo","acodec":"none","ext":"y4m","filesize":{}}},
            {{"url":"http://{addr}/a.wav?id=cdn","vcodec":"none","acodec":"pcm_s16le","ext":"wav","filesize":{}}}
        ]}}"#,
            video.len(),
            audio.len(),
        ),
        "https://youtu.be/fixture0002",
    )
    .unwrap();
    let stop = AtomicBool::new(false);
    let accepts = AtomicUsize::new(0);
    let bounded_reqs = AtomicUsize::new(0);
    let unbounded_reqs = AtomicUsize::new(0);
    listener.set_nonblocking(true).unwrap();

    thread::scope(|scope| {
        let (done, quit) = mpsc::channel::<()>();
        let stop = &stop;
        let accepts = &accepts;
        let bounded_reqs = &bounded_reqs;
        let unbounded_reqs = &unbounded_reqs;
        let video = &video;
        let audio = &audio;
        scope.spawn(move || {
            while quit.try_recv() == Err(mpsc::TryRecvError::Empty) {
                if let Ok((conn, _)) = listener.accept() {
                    accepts.fetch_add(1, Ordering::AcqRel);
                    scope.spawn(move || {
                        let _ = respond_cdn_physics(
                            conn,
                            video,
                            audio,
                            bounded_reqs,
                            unbounded_reqs,
                            stop,
                        );
                    });
                } else {
                    thread::sleep(Duration::from_millis(3));
                }
            }
            stop.store(true, Ordering::Release);
        });

        let since = Instant::now();
        engine.forward_resolved_url(&page, None, false).unwrap();
        let (start_ms, start_gap) = await_motion(&engine, 0.0, since);
        let mut seek_times = Vec::new();
        for target in [28.0, 39.0, 12.0] {
            let since = Instant::now();
            seek(&engine, target);
            let (ms, gap) = await_motion(&engine, target, since);
            eprintln!("cdn_physics target={target} resume_ms={ms} max_gap_ms={gap}");
            assert!(
                gap < MOTION_GAP_BUDGET_MS,
                "unexpected stall after seek to {target}: {gap}ms"
            );
            seek_times.push(ms);
        }
        eprintln!(
            "cdn_physics start_ms={start_ms} start_gap={start_gap} seeks={seek_times:?} accepts={} bounded={} unbounded={}",
            accepts.load(Ordering::Acquire),
            bounded_reqs.load(Ordering::Acquire),
            unbounded_reqs.load(Ordering::Acquire),
        );
        // The fixture throttles every unbounded Range request, so the
        // anti-throttle invariant is structural: no request may be unbounded.
        let accepts = accepts.load(Ordering::Acquire);
        let bounded = bounded_reqs.load(Ordering::Acquire);
        assert_eq!(unbounded_reqs.load(Ordering::Acquire), 0);
        assert!(bounded >= 4, "bounded ranges were not used: {bounded}");
        // Keep-alive reuse: a connection per request would make accepts reach
        // bounded. Idle keep-alive connections that the fixture times out
        // after 2 s add reconnects on a slow runner, so bound the ratio.
        assert!(
            accepts * 2 <= bounded,
            "bounded ranges did not reuse keep-alive connections: accepts={accepts} bounded={bounded}"
        );
        assert!(
            start_ms < MOTION_BUDGET_MS,
            "cold start hit CDN throttle: {start_ms}ms"
        );
        assert!(
            seek_times.iter().all(|ms| *ms < MOTION_BUDGET_MS),
            "seek hit CDN throttle: {seek_times:?}"
        );
        drop(done);
    });
}

fn spawn_static_payload(content_type: &'static str, body: Vec<u8>) -> String {
    spawn_ranged_payload(content_type, body, false)
}

fn spawn_ranged_payload(
    content_type: &'static str,
    body: Vec<u8>,
    refuse_after_first_range: bool,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let body = std::sync::Arc::new(body);
    thread::spawn(move || {
        for _ in 0..32 {
            let Ok((mut conn, _)) = listener.accept() else {
                break;
            };
            let body = std::sync::Arc::clone(&body);
            thread::spawn(move || {
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut range = None;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    if let Some((name, val)) = line.split_once(':')
                        && name.trim().eq_ignore_ascii_case("Range")
                    {
                        range = val.trim().strip_prefix("bytes=").map(str::to_owned);
                    }
                }
                let total = body.len();
                let (start, end) = range
                    .as_deref()
                    .and_then(|v| v.split_once('-'))
                    .and_then(|(s, e)| {
                        let start = s.parse::<usize>().ok()?;
                        let end = e
                            .parse::<usize>()
                            .ok()
                            .unwrap_or(total.saturating_sub(1))
                            .min(total.saturating_sub(1));
                        (start < total && end >= start).then_some((start, end))
                    })
                    .unwrap_or((0, total.saturating_sub(1)));
                if refuse_after_first_range && start > 0 {
                    let _ = write!(
                        conn,
                        "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    return;
                }
                let slice = if total == 0 {
                    &[][..]
                } else {
                    &body[start..=end]
                };
                let _ = write!(
                    conn,
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: {content_type}\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                    slice.len()
                );
                let _ = conn.write_all(slice);
            });
        }
    });
    format!("http://{addr}/payload.bin")
}

#[test]
fn split_vod_rejects_playlist_edl_payloads_and_never_leaks_load_unsafe_playlists() {
    let _warm_cache = shares_warm_cache();
    let root = tempfile::tempdir().unwrap();
    let canary_wav = root.path().join("canary.wav");
    std::fs::write(&canary_wav, audio()).unwrap();

    let config = SessionConfig {
        schema_version: crate::protocol::SCHEMA_VERSION,
        app: AppIdentity {
            name: "Test".into(),
            platform: Platform::Linux,
        },
        data_dir: root.path().into(),
        config_dir: root.path().into(),
        cache_dir: root.path().into(),
        hwdec: None,
        mpv_options: vec![],
        shell_commands: vec![],
    };
    let options = [("vo".into(), "null".into()), ("ao".into(), "null".into())];
    let engine = MpvEngine::new(&config, "no", &options).unwrap();

    assert_eq!(engine.mpv.load_unsafe_playlists().unwrap(), Some(false));
    // 1. Malicious EDL/M3U payloads disguised with video/mp4 MIME must never open canary.wav.
    let edl_payload = format!("# mpv EDL v0\n{}\n", canary_wav.display()).into_bytes();
    let m3u_payload = format!("#EXTM3U\n{}\n", canary_wav.display()).into_bytes();
    let valid_audio = audio();
    let valid_video = video();

    for payload in [edl_payload, m3u_payload] {
        let bad_video_url = spawn_static_payload("video/mp4", payload.clone());
        let bad_audio_url = spawn_static_payload("audio/wav", valid_audio.clone());
        let page = parse_yt_dlp_json(
            &format!(
                r#"{{"duration":45,"requested_formats":[
                    {{"url":"{bad_video_url}","vcodec":"rawvideo","acodec":"none","ext":"mp4","filesize":{}}},
                    {{"url":"{bad_audio_url}","vcodec":"none","acodec":"pcm_s16le","ext":"wav","filesize":{}}}
                ]}}"#,
                payload.len(),
                valid_audio.len(),
            ),
            "https://youtu.be/malicious01",
        )
        .unwrap();
        let _ = engine.take_events();
        let _ = engine.forward_resolved_url(&page, None, false);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_error = false;
        while Instant::now() < deadline {
            if engine.take_events().iter().any(|ev| {
                matches!(
                    ev.event,
                    okp_mpv::MpvEvent::EndFile {
                        reason: okp_mpv::EndFileReason::Error(_),
                        ..
                    }
                )
            }) {
                saw_error = true;
                break;
            }
            assert!(
                engine.observe().tracks.is_empty(),
                "disguised playlist payload must never open canary local file"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            saw_error,
            "disguised playlist payload should fail cleanly with EndFile Error"
        );
        assert!(engine.observe().tracks.is_empty());
    }

    // 2. Legitimate split VOD plays with the minimum runtime-specific options.
    let v_url = spawn_static_payload("video/x-raw-yuv", valid_video.clone());
    let a_url = spawn_static_payload("audio/wav", valid_audio.clone());
    let legit_page = parse_yt_dlp_json(
        &format!(
            r#"{{"duration":45,"requested_formats":[
                {{"url":"{v_url}","vcodec":"rawvideo","acodec":"none","ext":"y4m","filesize":{}}},
                {{"url":"{a_url}","vcodec":"none","acodec":"pcm_s16le","ext":"wav","filesize":{}}}
            ]}}"#,
            valid_video.len(),
            valid_audio.len(),
        ),
        "https://youtu.be/legit000001",
    )
    .unwrap();
    let (legit_entry, _) = engine
        .forward_resolved_url(&legit_page, None, false)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let obs = engine.observe();
        if obs.playback.time_pos.is_some_and(|t| t >= 0.25)
            && obs
                .tracks
                .iter()
                .any(|tr| tr.selected && tr.kind == okp_mpv::TrackKind::Audio)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "legit split VOD must start playing"
        );
        thread::sleep(Duration::from_millis(10));
    }

    let restricted = okp_mpv::edl_restricts_callbacks(engine.mpv_version.as_deref());
    assert_eq!(
        engine.mpv.load_unsafe_playlists().unwrap(),
        Some(restricted)
    );
    // 3. Check the flag directly. Before mpv 0.40 a direct edl:// can
    // open a stream callback even with load-unsafe-playlists disabled.
    // The stop command is synchronous, but track-list can clear during
    // teardown. EndFile reports that the entry has actually been unloaded.
    wait_closed_unloaded(&engine, legit_entry, 9);
    assert!(engine.observe().tracks.is_empty());
    assert_eq!(engine.mpv.load_unsafe_playlists().unwrap(), Some(false));
    let _ = engine.take_events();
    let a2_url = spawn_static_payload("audio/wav", valid_audio.clone());
    let direct_uri =
        okp_core::youtube_stream::register_handoff(okp_core::youtube_stream::StreamSpec {
            url: a2_url,
            user_agent: None,
            referrer: None,
            content_length: Some(valid_audio.len() as u64),
            is_audio: true,
            private: true,
            ext_hint: Some("wav".into()),
            cache_scope: None,
            resume_fraction: None,
            allow_test_loopback: true,
        });
    let plain_edl = format!(
        "edl://!no_clip;!no_chapters;%{}%{direct_uri}",
        direct_uri.len()
    );
    let _ = engine.mpv.load_with_file_options_sync(&plain_edl, &[]);
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut callback_opened = false;
    let mut saw_refusal = false;
    while Instant::now() < deadline {
        if engine.take_events().iter().any(|ev| {
            matches!(
                ev.event,
                okp_mpv::MpvEvent::EndFile {
                    reason: okp_mpv::EndFileReason::Error(_),
                    ..
                }
            )
        }) {
            saw_refusal = true;
            break;
        }
        if engine
            .observe()
            .tracks
            .iter()
            .any(|tr| tr.kind == okp_mpv::TrackKind::Audio)
        {
            callback_opened = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(engine.mpv.load_unsafe_playlists().unwrap(), Some(false));
    assert_eq!(
        (callback_opened, saw_refusal),
        (!restricted, restricted),
        "ordinary EDL must follow the runtime's default origin rules"
    );
}

fn test_engine(root: &std::path::Path) -> MpvEngine {
    test_engine_with_options(
        root,
        &[("vo".into(), "null".into()), ("ao".into(), "null".into())],
    )
}

fn test_engine_with_options(root: &std::path::Path, options: &[(String, String)]) -> MpvEngine {
    let config = SessionConfig {
        schema_version: crate::protocol::SCHEMA_VERSION,
        app: AppIdentity {
            name: "Test".into(),
            platform: Platform::Linux,
        },
        data_dir: root.to_path_buf(),
        config_dir: root.to_path_buf(),
        cache_dir: root.to_path_buf(),
        hwdec: None,
        mpv_options: vec![],
        shell_commands: vec![],
    };
    MpvEngine::new(&config, "no", options).unwrap()
}

#[test]
fn youtube_guest_refusal_emits_no_pcm_and_the_replacement_can_play() {
    let _warm_cache = shares_warm_cache();
    let root = tempfile::tempdir().unwrap();
    let sink = root.path().join("output.pcm");
    let engine = test_engine_with_options(
        root.path(),
        &[
            ("vo".into(), "null".into()),
            ("ao".into(), "pcm".into()),
            ("ao-pcm-file".into(), sink.to_string_lossy().into_owned()),
            ("ao-pcm-waveheader".into(), "no".into()),
        ],
    );
    let bytes = || std::fs::metadata(&sink).map_or(0, |meta| meta.len());
    let page = |refuse| {
        let body = audio();
        let size = body.len();
        let url = spawn_ranged_payload("audio/wav", body, refuse);
        parse_yt_dlp_json(
            &format!(r#"{{"duration":{LEN},"url":"{url}","ext":"wav","filesize":{size}}}"#),
            "https://youtu.be/fixture01",
        )
        .unwrap()
    };
    let (_, _, held) = engine
        .start_resolved_url(&page(true), None, false, None, true, false)
        .unwrap();
    assert!(held);
    let deadline = Instant::now() + Duration::from_secs(5);
    while engine.youtube_handoff_refusal() != Some(403) {
        assert!(
            Instant::now() < deadline,
            "the test must exercise a real range refusal"
        );
        thread::sleep(Duration::from_millis(5));
    }
    engine.stop_for_resolution();
    assert_eq!(
        bytes(),
        0,
        "no samples from a rejected guest may reach the output"
    );
    let (_, _, held) = engine
        .start_resolved_url(&page(false), None, false, None, false, false)
        .unwrap();
    assert!(!held);
    let deadline = Instant::now() + Duration::from_secs(5);
    while bytes() == 0 {
        assert!(
            Instant::now() < deadline,
            "the same output must accept the replacement"
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(engine.youtube_handoff_refusal(), None);
    engine.stop_for_resolution();
}

fn split_vod_page(
    v_url: &str,
    a_url: &str,
    v_len: usize,
    a_len: usize,
    id: &str,
) -> ResolvedUrlStream {
    parse_yt_dlp_json(
        &format!(
            r#"{{"duration":{LEN},"http_headers":{{"User-Agent":"OKP-Fixture"}},"requested_formats":[
                {{"url":"{v_url}","vcodec":"rawvideo","acodec":"none","ext":"y4m","filesize":{v_len}}},
                {{"url":"{a_url}","vcodec":"none","acodec":"pcm_s16le","ext":"wav","filesize":{a_len}}}
            ]}}"#
        ),
        &format!("https://youtu.be/{id}"),
    )
    .unwrap()
}

fn read_range_offset(conn: &TcpStream) -> Option<(String, usize, Option<usize>)> {
    conn.set_nonblocking(false).unwrap();
    let mut reader = BufReader::new(conn.try_clone().ok()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).ok()? == 0 {
        return None;
    }
    let path = req_line.split_whitespace().nth(1)?.to_owned();
    let mut start = 0usize;
    let mut end = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, val)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("Range")
            && let Some((s, e)) = val.trim().strip_prefix("bytes=")?.split_once('-')
        {
            start = s.parse().ok()?;
            end = e.parse().ok();
        }
    }
    Some((path, start, end))
}

#[test]
fn split_vod_recovers_from_truncated_and_empty_range_responses_during_seek() {
    let _warm_cache = shares_warm_cache();
    let root = tempfile::tempdir().unwrap();
    let engine = test_engine(root.path());
    let video = video();
    let audio = audio();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    let v_faults = AtomicUsize::new(0);
    let a_faults = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);

    let v_url = format!("http://{addr}/v.y4m");
    let a_url = format!("http://{addr}/a.wav");
    let page = split_vod_page(&v_url, &a_url, video.len(), audio.len(), "fault000001");

    thread::scope(|scope| {
        let (done, quit) = mpsc::channel::<()>();
        let stop = &stop;
        let v_faults = &v_faults;
        let a_faults = &a_faults;
        let video = &video;
        let audio = &audio;
        scope.spawn(move || {
            while quit.try_recv() == Err(mpsc::TryRecvError::Empty) {
                if let Ok((mut conn, _)) = listener.accept() {
                    scope.spawn(move || {
                        let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = conn.set_write_timeout(Some(Duration::from_secs(2)));
                        let Some((path, start, req_end)) = read_range_offset(&conn) else {
                            return;
                        };
                        let is_video = path.starts_with("/v.");
                        let body = if is_video { video } else { audio };
                        let rate = if is_video { VIDEO } else { AUDIO };
                        if start >= body.len() {
                            let _ = write!(
                                conn,
                                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            return;
                        }
                        let end = req_end
                            .unwrap_or_else(|| body.len() - 1)
                            .min(body.len() - 1);
                        if end < start {
                            return;
                        }
                        let mime = if is_video {
                            "video/x-raw-yuv"
                        } else {
                            "audio/wav"
                        };
                        if start > rate * 10 {
                            if is_video {
                                match v_faults.fetch_add(1, Ordering::AcqRel) {
                                    0 => {
                                        // Empty 206 body with Content-Length: 0
                                        let _ = write!(
                                            conn,
                                            "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                            body.len()
                                        );
                                        return;
                                    }
                                    1 => {
                                        // Advertised full range, truncated mid-body
                                        let full_len = end - start + 1;
                                        let _ = write!(
                                            conn,
                                            "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {full_len}\r\nConnection: close\r\n\r\n",
                                            body.len()
                                        );
                                        let partial = (16 * 1024).min(full_len);
                                        let _ = conn.write_all(&body[start..start + partial]);
                                        return;
                                    }
                                    _ => {}
                                }
                            } else if a_faults.fetch_add(1, Ordering::AcqRel) == 0 {
                                // Truncated audio chunk on seek
                                let full_len = end - start + 1;
                                let _ = write!(
                                    conn,
                                    "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {full_len}\r\nConnection: close\r\n\r\n",
                                    body.len()
                                );
                                let partial = (8 * 1024).min(full_len);
                                let _ = conn.write_all(&body[start..start + partial]);
                                return;
                            }
                        }
                        if stop.load(Ordering::Acquire) {
                            return;
                        }
                        let slice = &body[start..=end];
                        let _ = write!(
                            conn,
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                            body.len(),
                            slice.len()
                        );
                        let _ = conn.write_all(slice);
                    });
                } else {
                    thread::sleep(Duration::from_millis(3));
                }
            }
            stop.store(true, Ordering::Release);
        });

        let _ = engine.take_events();
        let since = Instant::now();
        engine.forward_resolved_url(&page, None, false).unwrap();
        let (start_ms, _) = await_motion(&engine, 0.0, since);
        let since = Instant::now();
        seek(&engine, 28.0);
        let (seek_fwd_ms, seek_fwd_gap) = await_motion(&engine, 28.0, since);
        let since = Instant::now();
        seek(&engine, 14.0);
        let (seek_back_ms, seek_back_gap) = await_motion(&engine, 14.0, since);
        let events = engine.take_events();
        assert!(
            !events.iter().any(|ev| matches!(
                ev.event,
                okp_mpv::MpvEvent::EndFile {
                    reason: okp_mpv::EndFileReason::Eof | okp_mpv::EndFileReason::Error(_),
                    ..
                }
            )),
            "transient 206 empty/truncated responses must recover without EndFile: {events:?}"
        );
        assert!(
            v_faults.load(Ordering::Acquire) >= 2 && a_faults.load(Ordering::Acquire) >= 1,
            "both video and audio seek fault branches must be exercised"
        );
        eprintln!(
            "seek_fault_recovery start_ms={start_ms} fwd_ms={seek_fwd_ms}(gap={seek_fwd_gap}) back_ms={seek_back_ms}(gap={seek_back_gap})"
        );
        engine.forward(&Command::Close {}, 99).unwrap();
        drop(done);
    });
}

#[test]
fn split_vod_hung_server_aborts_quickly_on_close_and_switch() {
    let _warm_cache = shares_warm_cache();
    let root = tempfile::tempdir().unwrap();
    let engine = test_engine(root.path());
    let video = video();
    let audio = audio();

    // Hung server: serves just enough header + frames to enter active playback,
    // then stalls mid-body so stream_cb read_fn is actively blocked in recv.
    let hung_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    hung_listener.set_nonblocking(true).unwrap();
    let hung_addr = hung_listener.local_addr().unwrap();
    let hung_v = format!("http://{hung_addr}/v.y4m");
    let hung_a = format!("http://{hung_addr}/a.wav");
    let hung_page = split_vod_page(&hung_v, &hung_a, video.len(), audio.len(), "hung0000001");

    let healthy_v = spawn_static_payload("video/x-raw-yuv", video.clone());
    let healthy_a = spawn_static_payload("audio/wav", audio.clone());
    let healthy_page = split_vod_page(
        &healthy_v,
        &healthy_a,
        video.len(),
        audio.len(),
        "healthy0001",
    );

    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        let (done, quit) = mpsc::channel::<()>();
        let stop = &stop;
        let video = &video;
        let audio = &audio;
        scope.spawn(move || {
            while quit.try_recv() == Err(mpsc::TryRecvError::Empty) {
                if let Ok((mut conn, _)) = hung_listener.accept() {
                    scope.spawn(move || {
                        let _ = conn.set_read_timeout(Some(Duration::from_secs(1)));
                        let Some((path, start, req_end)) = read_range_offset(&conn) else {
                            return;
                        };
                        let is_video = path.starts_with("/v.");
                        let body = if is_video { video } else { audio };
                        let mime = if is_video {
                            "video/x-raw-yuv"
                        } else {
                            "audio/wav"
                        };
                        if start == 0 {
                            let end = req_end
                                .unwrap_or_else(|| body.len() - 1)
                                .min(body.len() - 1);
                            let full_len = end - start + 1;
                            let _ = write!(
                                conn,
                                "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {full_len}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            // Enough initial bytes for demuxer open, then hang forever mid-body.
                            let burst = (384 * 1024).min(full_len);
                            let _ = conn.write_all(&body[start..start + burst]);
                        }
                        let hang_deadline = Instant::now() + Duration::from_secs(15);
                        while !stop.load(Ordering::Acquire) && Instant::now() < hang_deadline {
                            thread::sleep(Duration::from_millis(20));
                        }
                    });
                } else {
                    thread::sleep(Duration::from_millis(3));
                }
            }
            stop.store(true, Ordering::Release);
        });

        // 1. Switching away from a hung stream to a healthy stream must complete quickly.
        engine
            .forward_resolved_url(&hung_page, None, false)
            .unwrap();
        thread::sleep(Duration::from_millis(120));
        let t_switch = Instant::now();
        let since = Instant::now();
        engine
            .forward_resolved_url(&healthy_page, None, false)
            .unwrap();
        let switch_ms = t_switch.elapsed().as_millis();
        assert!(
            switch_ms < HUNG_ABORT_BUDGET_MS,
            "switching away from hung stream blocked too long: {switch_ms}ms"
        );
        let (healthy_start_ms, _) = await_motion(&engine, 0.0, since);

        // 2. Closing a hung stream directly must also abort immediately.
        engine
            .forward_resolved_url(&hung_page, None, false)
            .unwrap();
        thread::sleep(Duration::from_millis(120));
        let t_close = Instant::now();
        engine.forward(&Command::Close {}, 42).unwrap();
        let close_ms = t_close.elapsed().as_millis();
        assert!(
            close_ms < HUNG_ABORT_BUDGET_MS,
            "Close on hung stream blocked too long: {close_ms}ms"
        );
        eprintln!(
            "hung_abort switch_ms={switch_ms} healthy_start_ms={healthy_start_ms} close_ms={close_ms}"
        );
        stop.store(true, Ordering::Release);
        drop(done);
    });
}

#[test]
fn split_vod_warm_reopen_resumes_without_stall() {
    let _warm_cache = owns_warm_cache();
    let root = tempfile::tempdir().unwrap();
    let engine = test_engine(root.path());
    let video = video();
    let audio = audio();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    let slow_reopen = AtomicBool::new(false);
    let reopen_at = OnceLock::<Instant>::new();
    let cold_requests = Mutex::new(Vec::new());
    let stop = AtomicBool::new(false);
    let v_url = format!("http://{addr}/v.y4m");
    let a_url = format!("http://{addr}/a.wav");
    let page = split_vod_page(&v_url, &a_url, video.len(), audio.len(), "warm0000001");

    thread::scope(|scope| {
        let (done, quit) = mpsc::channel::<()>();
        let slow_reopen = &slow_reopen;
        let reopen_at = &reopen_at;
        let cold_requests = &cold_requests;
        let stop = &stop;
        let video = &video;
        let audio = &audio;
        scope.spawn(move || {
            while quit.try_recv() == Err(mpsc::TryRecvError::Empty) {
                if let Ok((mut conn, _)) = listener.accept() {
                    scope.spawn(move || {
                        conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                        conn.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
                        let Some((path, start, req_end)) = read_range_offset(&conn) else {
                            return;
                        };
                        if slow_reopen.load(Ordering::Acquire) {
                            let at = reopen_at.get().map_or(0, |at| at.elapsed().as_millis());
                            cold_requests
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .push((path.clone(), start, req_end, at));
                            thread::sleep(Duration::from_millis(280));
                        }
                        if stop.load(Ordering::Acquire) {
                            return;
                        }
                        let is_video = path.starts_with("/v.");
                        let body = if is_video { video } else { audio };
                        let mime = if is_video {
                            "video/x-raw-yuv"
                        } else {
                            "audio/wav"
                        };
                        if start >= body.len() {
                            return;
                        }
                        let end = req_end
                            .unwrap_or_else(|| body.len() - 1)
                            .min(body.len() - 1);
                        if end < start {
                            return;
                        }
                        let slice = &body[start..=end];
                        let _ = write!(
                            conn,
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                            body.len(),
                            slice.len()
                        );
                        let _ = conn.write_all(slice);
                    });
                } else {
                    thread::sleep(Duration::from_millis(3));
                }
            }
            stop.store(true, Ordering::Release);
        });

        let since = Instant::now();
        engine.forward_resolved_url(&page, None, false).unwrap();
        let _ = await_motion(&engine, 0.0, since);
        let since = Instant::now();
        seek(&engine, 28.0);
        let _ = await_motion(&engine, 28.0, since);

        engine.forward(&Command::Close {}, 10).unwrap();
        let close_deadline = Instant::now() + Duration::from_secs(2);
        while !engine.observe().tracks.is_empty() && Instant::now() < close_deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(engine.observe().tracks.is_empty());

        slow_reopen.store(true, Ordering::Release);
        reopen_at.get_or_init(Instant::now);
        let since = Instant::now();
        engine
            .forward_resolved_url(&page, Some(28.0), false)
            .unwrap();
        let (warm_ms, warm_gap) = await_motion(&engine, 28.0, since);
        let cold = cold_requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        eprintln!("warm_reopen_resume warm_ms={warm_ms} max_gap={warm_gap} cold_requests={cold:?}");
        assert!(
            warm_gap < MOTION_GAP_BUDGET_MS,
            "warm reopen stalled after resume: max_gap={warm_gap}ms cold_requests={cold:?}"
        );
        // A cold open must read each track's header at offset 0; a warm
        // reopen serves it from the cache. Read-ahead past the cached resume
        // window may still go to the network.
        assert!(
            cold.iter().all(|(_, start, _, _)| *start > 0),
            "warm reopen re-requested a track head: {cold:?}"
        );
        assert!(
            warm_ms < MOTION_BUDGET_MS,
            "warm reopen took too long to resume: {warm_ms}ms cold_requests={cold:?}"
        );
        engine.forward(&Command::Close {}, 11).unwrap();
        drop(done);
    });
}

fn wait_closed_unloaded(engine: &MpvEngine, entry: Option<i64>, req_id: u64) {
    let _ = engine.take_events();
    engine.forward(&Command::Close {}, req_id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut stopped = false;
    loop {
        for ev in engine.take_events() {
            if let okp_mpv::MpvEvent::EndFile { reason, .. } = ev.event {
                if entry.is_some() {
                    assert_eq!(ev.playlist_entry_id, entry);
                }
                assert_eq!(reason, okp_mpv::EndFileReason::Stop);
                stopped = true;
            }
        }
        if stopped && engine.observe().tracks.is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "split VOD failed to unload after Close (EndFile Stop: {stopped})"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn split_vod_probed_initial_range_plays_edl_without_re_requesting_offset_zero() {
    let _warm_cache = shares_warm_cache();
    use okp_core::url_resolver::ResolveControl;
    use okp_core::youtube_access::{StreamCheck, probe_loopback_vod_fixture};

    let root = tempfile::tempdir().unwrap();
    let engine = test_engine(root.path());
    let video = video();
    let audio = audio();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let v_zero = AtomicUsize::new(0);
    let a_zero = AtomicUsize::new(0);
    let serve_edl = AtomicBool::new(false);
    let stop = AtomicBool::new(false);

    let v_url = format!("http://{addr}/v.y4m");
    let a_url = format!("http://{addr}/a.wav");
    let page = split_vod_page(&v_url, &a_url, video.len(), audio.len(), "probe000001");

    thread::scope(|scope| {
        let (done, quit) = mpsc::channel::<()>();
        let v_zero_ref = &v_zero;
        let a_zero_ref = &a_zero;
        let serve_edl_ref = &serve_edl;
        let stop_ref = &stop;
        let video_ref = &video;
        let audio_ref = &audio;
        scope.spawn(move || {
            while quit.try_recv() == Err(mpsc::TryRecvError::Empty) {
                if let Ok((mut conn, _)) = listener.accept() {
                    scope.spawn(move || {
                        let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = conn.set_write_timeout(Some(Duration::from_secs(2)));
                        let Some((path, start, req_end)) = read_range_offset(&conn) else {
                            return;
                        };
                        let is_video = path.starts_with("/v.");
                        if start == 0 {
                            if is_video {
                                v_zero_ref.fetch_add(1, Ordering::AcqRel);
                            } else {
                                a_zero_ref.fetch_add(1, Ordering::AcqRel);
                            }
                        }
                        if stop_ref.load(Ordering::Acquire) {
                            return;
                        }
                        if is_video && serve_edl_ref.load(Ordering::Acquire) {
                            let edl = b"# mpv EDL v0\n/etc/passwd\n";
                            let _ = write!(
                                conn,
                                "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-{}/{}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                                edl.len() - 1,
                                edl.len(),
                                edl.len()
                            );
                            let _ = conn.write_all(edl);
                            return;
                        }
                        let body = if is_video { video_ref } else { audio_ref };
                        let mime = if is_video {
                            "video/x-raw-yuv"
                        } else {
                            "audio/wav"
                        };
                        if start >= body.len() {
                            return;
                        }
                        let end = req_end
                            .unwrap_or_else(|| body.len() - 1)
                            .min(body.len() - 1);
                        if end < start {
                            return;
                        }
                        let slice = &body[start..=end];
                        let _ = write!(
                            conn,
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                            body.len(),
                            slice.len()
                        );
                        let _ = conn.write_all(slice);
                    });
                } else {
                    thread::sleep(Duration::from_millis(3));
                }
            }
            stop_ref.store(true, Ordering::Release);
        });

        // 1. Public split VOD plays EDL using streamed probe response with zero duplicate byte-0 fetch.
        let control = ResolveControl::new();
        let (check, probed) = probe_loopback_vod_fixture(&page, &control);
        assert_eq!(check, StreamCheck::Served);
        let probed = probed.expect("probe must return open handoffs");
        assert!(probed.video.is_some() && probed.audio.is_some());

        let since = Instant::now();
        let (pub_entry, _) = engine
            .forward_resolved_url_with_probe(&page, None, false, Some(probed))
            .unwrap();
        let (start_ms, gap_ms) = await_motion(&engine, 0.0, since);
        assert_eq!(
            v_zero.load(Ordering::Acquire),
            1,
            "split video byte 0 must be fetched once across probe + EDL playback"
        );
        assert_eq!(
            a_zero.load(Ordering::Acquire),
            1,
            "split audio byte 0 must be fetched once across probe + EDL playback"
        );
        eprintln!("probe_handoff_edl start_ms={start_ms} gap_ms={gap_ms}");
        wait_closed_unloaded(&engine, pub_entry, 1);

        // 2. Private open bypasses any probed handoff and performs its own isolated fetch.
        let (check_p, probed_p) = probe_loopback_vod_fixture(&page, &control);
        assert_eq!(check_p, StreamCheck::Served);
        let since = Instant::now();
        let (priv_entry, _) = engine
            .forward_resolved_url_with_probe(&page, None, true, probed_p)
            .unwrap();
        let _ = await_motion(&engine, 0.0, since);
        assert!(
            v_zero.load(Ordering::Acquire) >= 3 && a_zero.load(Ordering::Acquire) >= 3,
            "Private open must bypass probed handoff and perform its own isolated fetch"
        );
        wait_closed_unloaded(&engine, priv_entry, 2);

        // 3. Disguised `# mpv EDL v0` payload handed through probe fails closed in run_prewarm without leaking policy.
        serve_edl.store(true, Ordering::Release);
        let edl_page = split_vod_page(
            &format!("{v_url}?case=edl"),
            &a_url,
            25,
            audio.len(),
            "edl00000002",
        );
        let (check_edl, probed_edl) = probe_loopback_vod_fixture(&edl_page, &control);
        assert_eq!(check_edl, StreamCheck::Served);
        let _ = engine.take_events();
        let (edl_entry, _) = engine
            .forward_resolved_url_with_probe(&edl_page, None, false, probed_edl)
            .unwrap();
        let err_deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_error = false;
        while Instant::now() < err_deadline {
            if engine.take_events().into_iter().any(|ev| {
                matches!(
                    ev.event,
                    okp_mpv::MpvEvent::EndFile {
                        reason: okp_mpv::EndFileReason::Error(_),
                        ..
                    }
                ) && (edl_entry.is_none() || ev.playlist_entry_id == edl_entry)
            }) {
                saw_error = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_error, "disguised EDL probe handoff must fail cleanly");
        let unload_deadline = Instant::now() + Duration::from_secs(2);
        while !engine.observe().tracks.is_empty() && Instant::now() < unload_deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(engine.observe().tracks.is_empty());
        engine.forward(&Command::Close {}, 3).unwrap();
        assert_eq!(engine.mpv.load_unsafe_playlists().unwrap(), Some(false));
        drop(done);
    });
}

#[test]
fn isolated_signed_in_probe_handoff_avoids_duplicate_byte_zero_without_sharing_pool() {
    use okp_core::url_resolver::ResolveControl;
    use okp_core::youtube_access::{
        StreamCheck, probe_loopback_isolated_vod_fixture, probe_loopback_vod_fixture,
    };

    let root = tempfile::tempdir().unwrap();
    let engine = test_engine(root.path());
    let video = video();
    let audio = audio();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let v_zero = AtomicUsize::new(0);
    let a_zero = AtomicUsize::new(0);

    let v_url = format!("http://{addr}/v.y4m");
    let a_url = format!("http://{addr}/a.wav");
    let page = split_vod_page(&v_url, &a_url, video.len(), audio.len(), "iso00000001");

    thread::scope(|scope| {
        let (done, quit) = mpsc::channel::<()>();
        let v_zero_ref = &v_zero;
        let a_zero_ref = &a_zero;
        let video_ref = &video;
        let audio_ref = &audio;
        scope.spawn(move || {
            while quit.try_recv() == Err(mpsc::TryRecvError::Empty) {
                if let Ok((mut conn, _)) = listener.accept() {
                    scope.spawn(move || {
                        let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = conn.set_write_timeout(Some(Duration::from_secs(2)));
                        let Some((path, start, req_end)) = read_range_offset(&conn) else {
                            return;
                        };
                        let is_video = path.starts_with("/v.");
                        if start == 0 {
                            if is_video {
                                v_zero_ref.fetch_add(1, Ordering::AcqRel);
                            } else {
                                a_zero_ref.fetch_add(1, Ordering::AcqRel);
                            }
                        }
                        let body = if is_video { video_ref } else { audio_ref };
                        let mime = if is_video {
                            "video/x-raw-yuv"
                        } else {
                            "audio/wav"
                        };
                        if start >= body.len() {
                            return;
                        }
                        let end = req_end
                            .unwrap_or_else(|| body.len() - 1)
                            .min(body.len() - 1);
                        if end < start {
                            return;
                        }
                        let slice = &body[start..=end];
                        let _ = write!(
                            conn,
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                            body.len(),
                            slice.len()
                        );
                        let _ = conn.write_all(slice);
                    });
                } else {
                    thread::sleep(Duration::from_millis(3));
                }
            }
        });

        let control = ResolveControl::new();
        // 1. Isolated probe handoff avoids duplicate byte-0 fetch even when private=true.
        let (check_iso, probed_iso) = probe_loopback_isolated_vod_fixture(&page, &control);
        assert_eq!(check_iso, StreamCheck::Served);
        let probed_iso = probed_iso.expect("isolated probe must capture handoffs");
        assert!(probed_iso.is_isolated());
        let since = Instant::now();
        let (iso_entry, _) = engine
            .forward_resolved_url_with_probe(&page, None, true, Some(probed_iso))
            .unwrap();
        let _ = await_motion(&engine, 0.0, since);
        assert_eq!(
            v_zero.load(Ordering::Acquire),
            1,
            "isolated signed-in video byte 0 must be fetched once across probe + EDL playback"
        );
        assert_eq!(
            a_zero.load(Ordering::Acquire),
            1,
            "isolated signed-in audio byte 0 must be fetched once across probe + EDL playback"
        );
        wait_closed_unloaded(&engine, iso_entry, 1);

        // 2. Shared-pool public probe passed with private=true is still rejected and re-fetches.
        let (check_pub, probed_pub) = probe_loopback_vod_fixture(&page, &control);
        assert_eq!(check_pub, StreamCheck::Served);
        let since = Instant::now();
        let (priv_entry, _) = engine
            .forward_resolved_url_with_probe(&page, None, true, probed_pub)
            .unwrap();
        let _ = await_motion(&engine, 0.0, since);
        assert!(
            v_zero.load(Ordering::Acquire) >= 3 && a_zero.load(Ordering::Acquire) >= 3,
            "shared public probe must still be rejected when private=true"
        );
        wait_closed_unloaded(&engine, priv_entry, 2);
        drop(done);
    });
}
