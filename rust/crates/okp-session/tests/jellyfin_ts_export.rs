//! A real Direct Play session and clip export from a synthetic, non-zero-clock
//! Blu-ray transport stream. No external media, account or GUI is required.
mod common;

use common::{engine_lock, headless_config, wait_for};
use okp_core::{clip_export::discover_ffmpeg, jellyfin::Jellyfin};
use okp_session::{
    Session,
    clip_export::ClipExportAudio,
    protocol::{
        ClipExportAction, ClipExportActionResult, ClipExportFormat, ClipExportJobState, Command,
        DispatchResult, MediaSource, Query, QueryResult, Status,
    },
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::Command as Tool,
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

const ID: &str = "c17974a682154f8289a35fd0460da330";
const START: f64 = 34.375;
const LENGTH: f64 = 3.0;

fn run(tool: &mut Tool) -> Vec<u8> {
    let output = tool.output().unwrap();
    assert!(
        output.status.success(),
        "{tool:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn fixture(ffmpeg: &Path, source: &Path, dts: bool) -> Vec<u8> {
    // Each frame carries both a fast frame counter and a slower second counter.
    // Two independent tone transitions occur inside the requested clip.
    let mut command = Tool::new(ffmpeg);
    command
        .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i",
            "nullsrc=s=192x108:r=24:d=60,geq=lum='48+mod(if(lt(X,W/2),N*97,floor(N/24)*47),161)':cb=128:cr=128",
            "-f", "lavfi", "-i",
            "aevalsrc='0.2*sin(2*PI*t*if(lt(t,35.125),440,if(lt(t,36.875),1320,660)))':s=48000:d=60",
        ]);
    if dts {
        command.args([
            "-f",
            "lavfi",
            "-i",
            "sine=f=220:d=60:r=48000",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-map",
            "2:a",
            "-ac",
            "2",
            "-c:a",
            "dca",
            "-strict",
            "-2",
            "-b:a",
            "768k",
        ]);
    } else {
        command.args(["-c:a", "ac3", "-b:a", "192k"]);
    }
    run(command
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-threads",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "48",
            "-bf",
            "3",
            "-x264-params",
            "scenecut=0:b-adapt=0:open-gop=0",
            "-output_ts_offset",
            "600",
            "-muxrate",
            "10000000",
            "-mpegts_m2ts_mode",
            "1",
            "-f",
            "mpegts",
        ])
        .arg(source));
    let ffprobe = ffmpeg.with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    let report: Value = serde_json::from_slice(&run(Tool::new(ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=has_b_frames,avg_frame_rate,start_time",
            "-of",
            "json",
        ])
        .arg(source)))
    .unwrap();
    let video = &report["streams"][0];
    assert!(video["has_b_frames"].as_u64().unwrap() > 0);
    assert_eq!(video["avg_frame_rate"], "24/1");
    let start = video["start_time"]
        .as_str()
        .unwrap()
        .parse::<f64>()
        .unwrap();
    assert!((599.0..603.0).contains(&start), "source PTS {start}");
    let bytes = std::fs::read(source).unwrap();
    assert!(
        bytes.len() > 64 << 20,
        "must exceed the small-file shortcut"
    );
    let (packets, tail) = bytes.as_chunks::<192>();
    assert!(tail.is_empty());
    assert!(packets.iter().all(|packet| packet[4] == 0x47));
    bytes
}

#[derive(Debug)]
enum Request {
    Download,
    Range(usize, usize),
}

fn respond(mut socket: TcpStream, data: &[u8], log: &Mutex<Vec<Request>>) {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut input = BufReader::new(&socket);
    let mut line = String::new();
    input.read_line(&mut line).unwrap();
    let mut length = 0;
    let mut range = None;
    let mut signed = false;
    for header in input.by_ref().lines() {
        let header = header.unwrap();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').unwrap();
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "authorization" => signed = value.contains("Token=\"fictional-token\""),
            "content-length" => length = value.parse().unwrap(),
            "range" => {
                let pair = value
                    .strip_prefix("bytes=")
                    .unwrap()
                    .split_once('-')
                    .unwrap();
                range = Some((
                    pair.0.parse::<usize>().unwrap(),
                    pair.1.parse::<usize>().unwrap(),
                ));
            }
            _ => {}
        }
    }
    input.read_exact(&mut vec![0; length]).unwrap();
    let target = line.split_whitespace().nth(1).unwrap();
    assert!(!target.contains("fictional-token"));
    let login = target == "/Users/AuthenticateByName";
    assert!(login || signed, "missing authorization for {target}");
    if let Some((first, last)) = range {
        assert!(first <= last && last < data.len());
        let entry = if target == format!("/Items/{ID}/Download") {
            assert_eq!((first, last), (0, 0));
            Request::Download
        } else {
            assert!(target.starts_with(&format!("/Videos/{ID}/stream?")));
            assert!(
                target.contains("static=true") && target.contains(&format!("mediaSourceId={ID}"))
            );
            Request::Range(first, last)
        };
        log.lock().unwrap().push(entry);
        let bytes = &data[first..=last];
        write!(socket, "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Length: {}\r\nContent-Range: bytes {first}-{last}/{}\r\nETag: \"fixture-v1\"\r\n\r\n",
               bytes.len(), data.len()).unwrap();
        // A seek or stopping the paused decoder can abandon a buffered range.
        let _ = socket.write_all(bytes);
        return;
    }
    let response = if login {
        json!({"User":{"Name":"Viewer"},"AccessToken":"fictional-token"})
    } else if target == format!("/Items/{ID}/Ancestors") {
        json!([{"Id":"00000000000000000000000000000901","Name":"Movies","Type":"CollectionFolder"}])
    } else if target.starts_with("/Items?") {
        json!({"Items":[{"Id":ID,"Name":"Clock test","Type":"Movie"}]})
    } else {
        assert_eq!(target, format!("/Items/{ID}/PlaybackInfo"));
        json!({"MediaSources":[{"Id":ID,"Protocol":"File","SupportsDirectPlay":true,
            "Container":"ts","Size":data.len(),"RunTimeTicks":600_000_000,
            "MediaStreams":[{"Type":"Video"},{"Type":"Audio"}]}]})
    }
    .to_string();
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{response}",
        response.len()
    )
    .unwrap();
}

// Paused playback may hold one HTTP response open during the entire export.
fn with_origin(data: &[u8], exercise: impl FnOnce(&str)) -> Vec<Request> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let log = Mutex::new(Vec::new());
    thread::scope(|scope| {
        let (stop, receiver) = mpsc::channel::<()>();
        let requests = &log;
        scope.spawn(move || {
            while matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                match listener.accept() {
                    Ok((socket, _)) => {
                        scope.spawn(move || respond(socket, data, requests));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(e) => panic!("loopback accept: {e}"),
                }
            }
        });
        exercise(&address);
        drop(stop);
    });
    log.into_inner().unwrap()
}

fn export(server: &str, dir: &Path, output: &Path) {
    let mut library = Jellyfin::default();
    let mut send = |payload: Value| library.request(payload.to_string().as_bytes());
    assert_eq!(
        send(json!({"action":"login","server":server,"username":"Viewer","password":"demo"}))["user"],
        "Viewer"
    );
    assert_eq!(send(json!({"action":"recent"}))["items"][0]["id"], ID);
    let play = send(json!({"action":"play","id":ID}));
    let source = MediaSource::url(play["stream"].as_str().unwrap());
    let session = Session::new(&headless_config(dir)).expect("real libmpv");
    assert!(matches!(
        session.dispatch(&Command::Open {
            source: source.clone(),
            resume_from: None,
            audio_track: None,
            subtitle_track: None
        }),
        DispatchResult::Accepted { .. }
    ));
    assert!(
        wait_for(|| {
            let s = session.snapshot();
            s.status == Status::Paused
                && s.video.is_some_and(|v| (v.width, v.height) == (192, 108))
                && s.duration.is_some_and(|d| (d - 60.).abs() < 0.5)
        }),
        "M2TS playback did not load: {:?}",
        session.snapshot()
    );
    let initial = session.snapshot().time_pos.unwrap_or(0.);
    session.dispatch(&Command::SetPaused { paused: false });
    assert!(wait_for(|| session
        .snapshot()
        .time_pos
        .is_some_and(|time| time > initial + 0.15)));
    session.dispatch(&Command::SetPaused { paused: true });
    assert!(wait_for(|| session.snapshot().status == Status::Paused));
    let view = || {
        let QueryResult::ClipExport { view } = session.query(&Query::ClipExport {
            start_text: Some(START.to_string()),
            end_text: Some((START + LENGTH).to_string()),
            format: Some(ClipExportFormat::VideoClip),
        }) else {
            panic!("missing clip projection")
        };
        view
    };
    let selection = view();
    assert!(
        selection.source_eligible && selection.range_ready,
        "{selection:?}"
    );
    let result = session.dispatch(&Command::ClipExport {
        action: ClipExportAction::StartForSource {
            source_generation: selection.source_generation.unwrap(),
            start_seconds: START,
            end_seconds: START + LENGTH,
            format: ClipExportFormat::VideoClip,
            destination: output.to_str().unwrap().into(),
            audio: ClipExportAudio::Original,
        },
    });
    assert!(
        matches!(
            result,
            DispatchResult::ClipExport {
                result: ClipExportActionResult::Started { .. }
            }
        ),
        "{result:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        let job = view().job;
        if !job.state.is_active() {
            assert_eq!(job.state, ClipExportJobState::Completed, "{job:?}");
            assert!(
                (job.actual_duration_seconds.unwrap() - LENGTH).abs() < 0.1,
                "{job:?}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "export hung: {job:?}");
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(session.snapshot().source, Some(source));
    session.dispatch(&Command::Close {});
}

fn decode(ffmpeg: &Path, input: &Path, reference: bool, args: &[&str]) -> Vec<u8> {
    let mut command = Tool::new(ffmpeg);
    command
        .args(["-nostdin", "-v", "error", "-threads", "1", "-i"])
        .arg(input);
    // Output seek decodes the full original from its beginning. It does not
    // depend on TS byte estimation or the worker's timestamp rebasing.
    if reference {
        command.args(["-ss", &START.to_string(), "-t", &LENGTH.to_string()]);
    }
    run(command.args(args).arg("pipe:1"))
}

fn verify_content(ffmpeg: &Path, source: &Path, output: &Path) {
    const FRAME: usize = 32 * 18;
    let frames = |path, reference| {
        decode(
            ffmpeg,
            path,
            reference,
            &[
                "-map",
                "0:v:0",
                "-vf",
                "scale=32:18:flags=area,format=gray",
                "-fps_mode",
                "passthrough",
                "-f",
                "rawvideo",
            ],
        )
    };
    let reference = frames(source, true);
    let actual = frames(output, false);
    for data in [&reference, &actual] {
        assert_eq!(data.len() % FRAME, 0);
        assert!(
            (71..=73).contains(&(data.len() / FRAME)),
            "{} frames",
            data.len() / FRAME
        );
    }
    // Compare the complete sequence allowing a single frame of PTS rounding.
    let error = [(0, 0), (1, 0), (0, 1)]
        .into_iter()
        .map(|(a, b)| {
            let expected = &reference[a * FRAME..];
            let observed = &actual[b * FRAME..];
            let sum: usize = expected
                .iter()
                .zip(observed)
                .map(|(x, y)| x.abs_diff(*y) as usize)
                .sum();
            sum as f64 / expected.len().min(observed.len()) as f64
        })
        .fold(f64::INFINITY, f64::min);
    assert!(error < 4.0, "wrong video interval, mean luma error {error}");

    let tone = |path, reference| {
        let bytes = decode(
            ffmpeg,
            path,
            reference,
            &["-map", "0:a:0", "-ar", "48000", "-ac", "1", "-f", "s16le"],
        );
        let (pcm, remainder) = bytes.as_chunks::<2>();
        assert!(remainder.is_empty());
        let samples: Vec<_> = pcm.iter().copied().map(i16::from_le_bytes).collect();
        assert!((samples.len() as f64 / 48000. - LENGTH).abs() < 0.06);
        // In 20 ms the middle tone has 26 positive crossings, the others 9 or 13.
        let high: Vec<_> = samples
            .as_chunks::<960>()
            .0
            .iter()
            .enumerate()
            .filter_map(|(i, block)| {
                let crossings = block.windows(2).filter(|w| w[0] <= 0 && w[1] > 0).count();
                (crossings > 19).then_some(i)
            })
            .collect();
        assert!(
            (85..=90).contains(&high.len()),
            "missing or mistimed audio marker {high:?}"
        );
        [high[0], *high.last().unwrap()]
    };
    let expected = tone(source, true);
    let observed = tone(output, false);
    for (a, b) in expected.into_iter().zip(observed) {
        assert!(
            a.abs_diff(b) <= 2,
            "Audio transitions {expected:?} vs {observed:?}"
        );
    }
    eprintln!(
        "M2TS clip: {} frames, video MAE {error:.2}, tone boundaries in 20ms units {expected:?} vs {observed:?}",
        actual.len() / FRAME
    );
}

#[test]
#[ignore = "requires libmpv, FFmpeg with libx264 and AC3, and ffprobe"]
fn real_jellyfin_m2ts_export_preserves_video_and_audio_timeline() {
    check_export(false);
}

#[test]
#[ignore = "requires libmpv, FFmpeg with libx264 and the dca encoder, and ffprobe"]
fn real_jellyfin_m2ts_export_uses_the_first_of_three_dts_tracks() {
    check_export(true);
}

fn check_export(dts: bool) {
    let _lock = engine_lock();
    let root = okp_test_fixtures::unique_temp_dir("okp-m2ts");
    let ffmpeg = discover_ffmpeg(&Default::default()).unwrap();
    let source = root.path().join("source.m2ts");
    let output = root.path().join("clip.mp4");
    let data = fixture(&ffmpeg, &source, dts);
    let log = with_origin(&data, |server| export(server, root.path(), &output));
    assert_eq!(
        log.iter()
            .filter(|r| matches!(r, Request::Download))
            .count(),
        1
    );
    assert!(matches!(log.first(), Some(Request::Range(0, 0))));
    let middle = (data.len() as f64 * START / 60.) as usize;
    let staged = &log[log
        .iter()
        .position(|r| matches!(r, Request::Download))
        .unwrap()
        + 1..];
    assert!(
        staged
            .iter()
            .any(|r| matches!(r, Request::Range(first,last) if (*first..=*last).contains(&middle))),
        "{staged:?}"
    );
    assert!(
        staged
            .iter()
            .all(|r| matches!(r, Request::Range(first,last) if last-first < 16 << 20)),
        "{staged:?}"
    );
    assert!(std::fs::read(&source).unwrap() == data, "original changed");
    eprintln!(
        "{} source bytes, after download permission: {staged:?}",
        data.len()
    );
    verify_content(&ffmpeg, &source, &output);
    root.close().unwrap();
}
