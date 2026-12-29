//! Exercise the complete authenticated Direct Play handoff on a disposable
//! loopback origin with a real headless libmpv. No Jellyfin account is needed.
mod common;

use common::{engine_lock, headless_config, tone_fixture, wait_for, write_media_fixture};
use okp_core::clip_export::{ClipExporterConfig, discover_ffmpeg};
use okp_core::jellyfin::Jellyfin;
use okp_core::seek_preview::PreviewCapability;
use okp_session::Session;
use okp_session::protocol::{
    Command, DispatchResult, Event, HistoryQuery, HistoryQueryResult, MediaSource, Query,
    QueryResult, SeekMode, SeekPrecision, Status,
};
use okp_session::seek_details::PREVIEW_FRAME_BYTES;
use okp_test_fixtures::unique_temp_dir;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::time::Duration;

const MOVIE: &str = "26d0a6ed629f4ef78fbe19b4c451952b";
const EDITION: &str = "c17974a682154f8289a35fd0460da330";

fn trickplay_sheet() -> Vec<u8> {
    let sheet = image::RgbImage::from_fn(320, 90, |x, _| {
        image::Rgb(if x < 160 { [255, 0, 0] } else { [0, 0, 255] })
    });
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode_image(&sheet)
        .unwrap();
    bytes
}

fn fixture(dir: &Path) -> (Vec<u8>, &'static str) {
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        write_media_fixture(dir);
        return (std::fs::read(tone_fixture(dir)).unwrap(), "wav");
    };
    let path = dir.join("direct.mp4");
    let status = std::process::Command::new(ffmpeg)
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=176x100:r=24:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=440:d=2",
            "-ac",
            "2",
            "-c:a",
            "aac",
            "-metadata:s:a:0",
            "language=eng",
            "-c:v",
            "mpeg4",
            "-g",
            "12",
            "-threads",
            "1",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    (std::fs::read(path).unwrap(), "mov,mp4,m4a,3gp,3g2,mj2")
}

fn serve(
    data: Vec<u8>,
    container: &'static str,
    sound: Vec<u8>,
    preselect: bool,
) -> (String, std::thread::JoinHandle<()>) {
    assert!(data.len() < 1_048_576);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let worker = std::thread::spawn(move || {
        // The details route reads PlaybackInfo and credits first. The
        // player then opens the chosen sidecars before any preview calls.
        let steps: &[usize] = if preselect {
            &[0, 1, 2, 9, 2, 10, 3, 4, 7, 8, 5, 6]
        } else if sound.is_empty() {
            &[0, 1, 2, 3, 4, 5, 6]
        } else {
            &[0, 1, 2, 3, 4, 5, 6, 7, 8]
        };
        for &step in steps {
            let mut socket = None;
            assert!(wait_for(|| {
                socket = listener.accept().ok();
                socket.is_some()
            }));
            let (mut client, _) = socket.unwrap();
            client.set_nonblocking(false).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut input = BufReader::new(&client);
            let mut line = String::new();
            input.read_line(&mut line).unwrap();
            let mut length = 0;
            let mut fields = String::new();
            for header in input.by_ref().lines() {
                let header = header.unwrap().to_ascii_lowercase();
                if header.is_empty() {
                    break;
                }
                if let Some(value) = header.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                fields.push_str(&header);
                fields.push('\n');
            }
            input.read_exact(&mut vec![0; length]).unwrap();
            assert!(!line.contains("synthetic-secret"));
            if step > 0 {
                assert!(fields.contains("token=\"synthetic-secret\""));
            }
            let (status, extra, bytes) = match step {
                0 => (200, String::new(), json!({"User":{"Name":"Harbour"},"AccessToken":"synthetic-secret"}).to_string().into_bytes()),
                1 => (200, String::new(), json!({"Items":[{"Id":MOVIE,"Name":"By the Sea","Type":"Movie"}]}).to_string().into_bytes()),
                2 => (200, String::new(), json!({"MediaSources":[{"Id":EDITION,"Protocol":"File","SupportsDirectPlay":true,"Container":container,"MediaStreams":[
                       {"Type":"Subtitle","Index":8,"Codec":"srt","Language":"eng","IsExternal":true},
                       {"Type":"Audio","Index":1,"Codec":"aac","Language":"eng"},
                       {"Type":"Audio","Index":7,"Codec":"aac","Language":"rus","Path":"/movies/Film.ru.m4a","IsExternal":true}
                    ]}]}).to_string().into_bytes()),
                9 => {
                    assert!(line.contains("People"));
                    (200,String::new(),json!({"Items":[{"Id":MOVIE,"Name":"By the Sea","Type":"Movie"}]}).to_string().into_bytes())
                }
                10 => {
                    assert!(line.contains("/Subtitles/8/0/Stream.srt"));
                    (200,String::new(),b"1\n00:00:00,000 --> 00:00:01,900\nHarbour\n".to_vec())
                }
                3 | 4 => {
                    let last = if step == 3 {0} else {data.len()-1};
                    assert!(line.starts_with(&format!("GET /Videos/{MOVIE}/stream?")));
                    assert!(fields.contains(&format!("range: bytes=0-{last}\n")));
                    (206, format!("Content-Range: bytes 0-{last}/{}\r\n",data.len()),data[..=last].to_vec())
                }
                5 => {
                    assert!(line.starts_with("GET /Items?"));
                    assert!(line.contains(MOVIE) && line.contains("Trickplay"));
                    let manifest = json!({"Items":[{"Id":MOVIE,"Trickplay":{(EDITION):{"160":{
                        "Width":160,"Height":90,"TileWidth":2,"TileHeight":1,
                        "ThumbnailCount":2,"Interval":1000
                    }}}}]});
                    (200, String::new(), manifest.to_string().into_bytes())
                }
                6 => {
                    assert!(line.starts_with(&format!("GET /Videos/{MOVIE}/Trickplay/160/0.jpg?")));
                    assert!(line.contains(EDITION));
                    (200, "Content-Type: image/jpeg\r\n".into(), trickplay_sheet())
                }
                _ => {
                    let last = if step == 7 {0} else {sound.len()-1};
                    assert!(line.starts_with(&format!("GET /OKPlayer/Audio/{MOVIE}/{EDITION}/7 ")));
                    assert!(fields.contains(&format!("range: bytes=0-{last}\n")));
                    (206, format!("Content-Range: bytes 0-{last}/{}\r\nContent-Type: audio/mp4\r\nETag: \"sidecar1\"\r\n", sound.len()),sound[..=last].to_vec())
                }
            };
            write!(
                client,
                "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n",
                bytes.len()
            )
            .unwrap();
            client.write_all(&bytes).unwrap();
        }
    });
    (address, worker)
}

#[test]
fn direct_play_reaches_the_main_player_seeks_and_leaves_no_history() {
    exercise_playback(false);
}

#[test]
fn movie_page_starts_with_selected_external_audio_and_subtitles() {
    exercise_playback(true);
}

/// A server that answers any number of requests and forgets nothing.
fn serve_film(data: Vec<u8>, container: &'static str) -> String {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let data = std::sync::Arc::new(data);
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let mut client = client.unwrap();
            let data = std::sync::Arc::clone(&data);
            std::thread::spawn(move || {
                let mut input = BufReader::new(client.try_clone().unwrap());
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                let (mut length, mut range) = (0, (0, data.len() - 1));
                for header in input.by_ref().lines() {
                    let header = header.unwrap().to_ascii_lowercase();
                    if header.is_empty() {
                        break;
                    }
                    if let Some(value) = header.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if let Some((from, to)) = header
                        .strip_prefix("range: bytes=")
                        .and_then(|value| value.split_once('-'))
                    {
                        let last = data.len() - 1;
                        range = (from.parse().unwrap(), to.parse().unwrap_or(last).min(last));
                    }
                }
                input.read_exact(&mut vec![0; length]).unwrap();
                let (status, extra, body) = if line.contains("/stream?") {
                    let (from, to) = range;
                    let extra = format!("Content-Range: bytes {from}-{to}/{}\r\n", data.len());
                    (206, extra, data[from..=to].to_vec())
                } else {
                    let reply = if line.contains("Authenticate") {
                        json!({"User":{"Name":"Harbour"},"AccessToken":"synthetic-secret"})
                    } else if line.contains("PlaybackInfo") {
                        json!({"MediaSources":[{"Id":EDITION,"Protocol":"File",
                            "SupportsDirectPlay":true,"Container":container,"MediaStreams":[]}]})
                    } else {
                        json!({"Items":[{"Id":MOVIE,"Name":"By the Sea","Type":"Movie"}]})
                    };
                    (200, String::new(), reply.to_string().into_bytes())
                };
                let head = format!(
                    "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n",
                    body.len()
                );
                // The player can go away in the middle of an answer.
                let _ = client
                    .write_all(head.as_bytes())
                    .and_then(|()| client.write_all(&body));
            });
        }
    });
    address
}

/// #1760: the address of a library film opens once, so a repeat stays in the open stream. The
/// account that goes away ends it with one failure and without false rounds.
#[test]
fn a_library_film_repeats_in_its_open_stream_until_its_account_leaves() {
    use okp_session::playlist::{PlaylistAction, RepeatMode};
    use okp_session::protocol::{EndReason, MpvOption, SnapshotChange};
    let _lock = engine_lock();
    let root = unique_temp_dir("okp-jellyfin-repeat");
    let Some(ffmpeg) = discover_ffmpeg(&ClipExporterConfig::default()) else {
        return;
    };
    // Some megabytes: the engine must need the server again for every round.
    let path = root.path().join("film.mp4");
    let made = std::process::Command::new(ffmpeg)
        .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
        .args(["testsrc2=s=640x360:r=24:d=2", "-c:v", "mpeg4", "-g", "12"])
        .args(["-b:v", "24M", "-minrate", "24M", "-maxrate", "24M"])
        .args(["-bufsize", "24M", "-movflags", "+faststart"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(made.success());
    let data = std::fs::read(path).unwrap();
    assert!(data.len() > 2 << 20, "{} bytes", data.len());
    let mut library = Jellyfin::default();
    let mut send = |payload: Value| library.request(payload.to_string().as_bytes());
    let server = serve_film(data, "mov,mp4,m4a,3gp,3g2,mj2");
    send(json!({"action":"login","server":server,"username":"Harbour","password":"demo"}));
    send(json!({"action":"recent"}));
    let prepared = send(json!({"action":"play","id":MOVIE}));
    let mut config = headless_config(root.path());
    // Nothing of what has played stays in memory, as with a film of an ordinary length.
    for (name, value) in [
        ("demuxer-max-bytes", "65536"),
        ("demuxer-max-back-bytes", "0"),
    ] {
        config.mpv_options.push(MpvOption {
            name: name.to_owned(),
            value: value.to_owned(),
        });
    }
    let session = Session::new(&config).expect("libmpv starts");
    session.dispatch(&Command::Open {
        source: MediaSource::url(prepared["stream"].as_str().unwrap()),
        resume_from: None,
        audio_track: None,
        subtitle_track: None,
    });
    let action = PlaylistAction::SetRepeat {
        mode: RepeatMode::One,
    };
    session.dispatch(&Command::Playlist { action });
    assert!(wait_for(|| session.snapshot().duration.is_some()));
    session.dispatch(&Command::SetPaused { paused: false });
    let (mut rounds, mut ends, mut failures) = (0, Vec::new(), Vec::new());
    let mut look = |rounds: &mut usize| {
        for event in session.drain_events() {
            match event {
                Event::FilmRepeated {} => *rounds += 1,
                Event::Error { message, .. } => failures.push(message),
                Event::SnapshotChanged { changes } => {
                    ends.extend(changes.into_iter().filter_map(|change| match change {
                        SnapshotChange::Status {
                            value: Status::Ended,
                        } => Some(()),
                        _ => None,
                    }));
                }
                _ => {}
            }
        }
        (ends.len(), failures.clone())
    };
    assert!(wait_for(|| {
        look(&mut rounds);
        rounds == 2
    }));
    assert_eq!(
        look(&mut rounds),
        (0, Vec::new()),
        "{:?}",
        session.snapshot()
    );
    drop(library);
    let ended = wait_for(|| look(&mut rounds).0 == 1);
    assert!(ended, "{rounds} rounds, {:?}", session.snapshot());
    let (_, failures) = look(&mut rounds);
    assert_eq!(failures.len(), 1, "one card: {failures:?}");
    assert!(rounds <= 3, "{rounds} rounds");
    assert_eq!(session.snapshot().end_reason, Some(EndReason::Error));
    drop(session);
    root.close().unwrap();
}

fn exercise_playback(preselect: bool) {
    let _lock = engine_lock();
    let root = unique_temp_dir("okp-jellyfin");
    let (data, container) = fixture(root.path());
    if preselect && container == "wav" {
        return;
    }
    let mut sound = Vec::new();
    if container != "wav" {
        let path = root.path().join("direct.ru.m4a");
        let ffmpeg = discover_ffmpeg(&ClipExporterConfig::default()).unwrap();
        assert!(
            std::process::Command::new(ffmpeg)
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=880:d=2",
                    "-ac",
                    "2",
                    "-c:a",
                    "aac",
                    "-metadata:s:a:0",
                    "language=rus"
                ])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        sound = std::fs::read(path).unwrap();
    }
    let (server, worker) = serve(data, container, sound, preselect);
    let mut library = Jellyfin::default();
    let mut send = |payload: Value| library.request(payload.to_string().as_bytes());
    assert_eq!(
        send(json!({"action":"login","server":server,"username":"Harbour","password":"demo"}))["user"],
        "Harbour"
    );
    assert_eq!(send(json!({"action":"recent"}))["items"][0]["id"], MOVIE);
    let prepared = if preselect {
        let page = send(json!({"action":"details","id":MOVIE}));
        let revision = page["versions"][0]["revision"].as_str().unwrap();
        send(json!({"action":"play","id":MOVIE,"version":EDITION,
            "selection":{"revision":revision,"audio":7,"subtitle":8}}))
    } else {
        send(json!({"action":"play","id":MOVIE}))
    };
    let stream = prepared["stream"].as_str().unwrap();
    let session = Session::new(&headless_config(root.path())).expect("libmpv starts");
    let result = session.dispatch(&Command::Open {
        source: MediaSource::url(stream),
        resume_from: Some(0.5),
        audio_track: None,
        subtitle_track: None,
    });
    assert!(
        matches!(result, DispatchResult::Accepted { .. }),
        "{result:?}"
    );
    assert!(
        wait_for(|| {
            let snapshot = session.snapshot();
            snapshot.status == Status::Paused
                && snapshot.duration.is_some_and(|d| (d - 2.0).abs() < 0.1)
        }),
        "{:?}",
        session.snapshot()
    );
    if container != "wav" {
        assert!(wait_for(|| session.snapshot().video.is_some()));
    }
    assert!(
        wait_for(|| session.snapshot().title.as_deref() == Some("By the Sea")),
        "{:?}",
        session.snapshot()
    );
    if preselect {
        use okp_session::protocol::TrackKind;
        for kind in [TrackKind::Audio, TrackKind::Subtitle] {
            assert!(
                wait_for(|| session
                    .snapshot()
                    .tracks
                    .iter()
                    .any(|t| t.kind == kind && t.external && t.selected)),
                "{:?}",
                session.snapshot().tracks
            );
        }
        // It is one of the server's, whatever its temporary file is called.
        let QueryResult::Tracks { tracks } = session.query(&Query::Tracks {}) else {
            panic!("no tracks");
        };
        assert_eq!(tracks.subtitles[1].label, "English · Jellyfin");
        assert!(tracks.subtitles[1].selected);
        let information = session.query(&Query::MediaInformation {
            app_build: "test".to_owned(),
            platform: "test".to_owned(),
        });
        let told = format!("{information:?}");
        assert!(
            told.contains("Jellyfin") && !told.contains(".srt"),
            "{told}"
        );
    }
    let QueryResult::SeekDetails { view } = session.query(&Query::SeekDetails {}) else {
        panic!("expected seek details")
    };
    assert_eq!(view.preview_capability, PreviewCapability::LocalThumbnail);
    let mut pixels = vec![0; PREVIEW_FRAME_BYTES];
    let mut keys = Vec::new();
    // 0.8 s still belongs to the red tile. Local keyframe rounding would
    // choose 1.0 s, the blue tile. Both hovers must share one JPEG request.
    for (fraction, channel) in [(0.4, 2), (0.8, 0)] {
        let QueryResult::SeekPreview { preview } = session.query(&Query::SeekPreview { fraction })
        else {
            panic!("expected a hover")
        };
        assert_eq!(preview.source_generation, view.source_generation);
        let key = preview.thumbnail_key.expect("Trickplay frame scheduled");
        assert!(wait_for(|| session.drain_events().into_iter().any(
            |event| {
                matches!(event, Event::SeekPreviewReady { key: ready, source_generation }
                if ready == key && source_generation == view.source_generation)
            }
        )));
        assert!(session.copy_preview_frame(&key, &mut pixels));
        let center = (45 * 160 + 80) * 4;
        assert!(pixels[center + channel] > 225 && pixels[center + 2 - channel] < 30);
        keys.push(key);
    }
    if !preselect && container != "wav" {
        check_external_audio(&session);
    }
    worker.join().unwrap();
    if !preselect && container != "wav" {
        check_jellyfin_subtitle_selection(&session, root.path());
    }
    let QueryResult::SeekPreview { preview } = session.query(&Query::SeekPreview { fraction: 0.6 })
    else {
        panic!("expected a cached hover")
    };
    assert!(preview.thumbnail_ready);
    assert_eq!(preview.thumbnail_key.as_ref(), keys.last());
    // The origin has stopped. Both arrow directions must still work inside
    // the buffered part of the movie, without a new connection.
    for (mode, seconds, expected) in [
        (SeekMode::Absolute, 1.25, 1.25),
        (SeekMode::Relative, -0.75, 0.50),
        (SeekMode::Relative, 0.75, 1.25),
    ] {
        assert!(matches!(
            session.dispatch(&Command::Seek {
                mode,
                precision: SeekPrecision::Exact,
                seconds,
            }),
            DispatchResult::Accepted { .. }
        ));
        assert!(
            wait_for(|| session
                .snapshot()
                .time_pos
                .is_some_and(|s| (s - expected).abs() < 0.1)),
            "{:?}",
            session.snapshot()
        );
    }
    session.dispatch(&Command::Close {});
    assert!(
        keys.iter()
            .all(|key| !session.copy_preview_frame(key, &mut pixels))
    );
    assert!(matches!(
        session.query(&Query::History {
            query: HistoryQuery::Privacy {}
        }),
        QueryResult::History {
            result: HistoryQueryResult::Privacy {
                entry_count: 0,
                private_session: false,
                ..
            }
        }
    ));
    drop(session);
    drop(library);
    root.close().unwrap();
}

fn check_jellyfin_subtitle_selection(session: &Session, root: &Path) {
    use okp_session::protocol::SubtitleAction;
    let QueryResult::SceneSelection {
        source_generation, ..
    } = session.query(&Query::SceneSelection {})
    else {
        panic!("missing playback generation");
    };
    let preload = |language: &str| {
        let path = root.join(format!("Jellyfin.{language}.srt"));
        std::fs::write(&path, "1\n00:00:00,100 --> 00:00:01,500\nHello\n").unwrap();
        let path = path.to_str().unwrap().to_owned();
        assert_eq!(
            session.dispatch(&Command::Subtitles {
                action: SubtitleAction::PreloadJellyfin {
                    path: path.clone(),
                    language: language.to_owned(),
                    source_generation,
                    kept: false,
                    location: None,
                },
            }),
            DispatchResult::Applied {}
        );
        path
    };
    let rows = || {
        let QueryResult::Tracks { tracks } = session.query(&Query::Tracks {}) else {
            panic!("no tracks");
        };
        tracks.subtitles
    };
    let first = preload("eng");
    assert!(wait_for(|| rows().len() == 2));
    assert!(rows()[0].selected, "Off must remain selected");
    assert!(rows()[1].label.contains("Jellyfin"));
    assert!(matches!(
        session.dispatch(&Command::AddSubtitle {
            path: first.clone()
        }),
        DispatchResult::Accepted { .. }
    ));
    assert!(wait_for(|| rows()[1].selected));
    assert_eq!(
        rows().len(),
        2,
        "explicit selection reuses the preloaded file"
    );
    // The engine itself tells of a choice at once. A busy machine can keep it from answering.
    let now = || {
        let mut answer = None;
        assert!(wait_for(|| {
            let QueryResult::SubtitleNow { answer: it } = session.query(&Query::SubtitleNow {})
            else {
                panic!("no answer of its kind");
            };
            answer = it;
            answer.is_some()
        }));
        let answer = answer.unwrap();
        assert_eq!(answer.source_generation, source_generation);
        (answer.track_id, answer.path)
    };
    let id = rows()[1].id;
    for choice in [None, id] {
        let command = Command::SelectTrack {
            kind: okp_session::protocol::TrackKind::Subtitle,
            id: choice,
        };
        assert!(matches!(
            session.dispatch(&command),
            DispatchResult::Accepted { .. }
        ));
        assert_eq!(now(), (choice, choice.map(|_| first.clone())));
    }
    assert!(wait_for(|| rows()[1].selected));
    preload("heb");
    assert!(wait_for(|| rows().len() == 3));
    assert!(
        rows()[1].selected,
        "a later sidecar must not replace the first"
    );
    assert!(!rows()[2].selected);
}

fn check_external_audio(session: &Session) {
    use okp_session::protocol::TrackKind;
    let audio = || {
        let QueryResult::Tracks { tracks } = session.query(&Query::Tracks {}) else {
            panic!("missing tracks")
        };
        tracks.audio
    };
    let menu = audio();
    assert_eq!(
        menu.len(),
        2,
        "the regular audio menu must offer the external language: {menu:?}"
    );
    assert!(menu[0].selected && !menu[1].selected && menu[1].label.contains("Русский"));
    let select = |id| {
        session.dispatch(&Command::SelectTrack {
            kind: TrackKind::Audio,
            id,
        })
    };
    assert!(matches!(
        select(menu[1].id),
        DispatchResult::Accepted { .. }
    ));
    assert!(
        wait_for(|| session
            .snapshot()
            .tracks
            .iter()
            .any(|t| t.kind == TrackKind::Audio
                && t.selected
                && t.external
                && t.lang.as_deref() == Some("rus"))),
        "{:?}",
        session.snapshot().tracks
    );
    assert_eq!(audio().len(), 2);
    select(menu[0].id);
    assert!(wait_for(|| audio()[0].selected));
    select(audio()[1].id);
    assert!(wait_for(|| audio().len() == 2 && audio()[1].selected));
}
