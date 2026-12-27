//! Fake-engine and fake `yt-dlp` behavioral tests for M31 Save Video. The tests that run
//! the fake `yt-dlp`, a Python script, need a Unix shebang.

use super::*;
use crate::protocol::{
    Command, DispatchResult, Event, Query, QueryResult, SaveVideoAction, SaveVideoActionResult,
    SaveVideoEvent, SaveVideoView, UrlResolverMode,
};
#[cfg(unix)]
use crate::protocol::{HistoryAction, ReplayCacheAction, SaveVideoPhase};
use okp_core::media_download::{DownloadJobId, DownloadedMedia};
use okp_core::replay_cache::ReplayCache;
#[cfg(unix)]
use okp_core::save_export::SavedVideoIndex;
use okp_core::settings_store::SettingsStore;
use okp_test_fixtures::unique_temp_dir;
use okp_test_fixtures::write_executable;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

fn session_with_profile(root: &Path) -> (Session, Arc<FakeState>) {
    let state = Arc::new(FakeState::default());
    lock(&state.observation).playback.volume = Some(100.0);
    let data_dir = root.join("data");
    let cache_dir = root.join("cache");
    let settings = SettingsStore::open_at(root.join("config/settings.json"));
    let history = SessionHistory::open(&data_dir);
    let session = Session::start_with_dirs(
        Box::new(FakeEngine(Arc::clone(&state))),
        history,
        Some(settings),
        Some(data_dir),
        Some(cache_dir),
    );
    (session, state)
}

fn save_view(session: &Session) -> SaveVideoView {
    match session.query(&Query::SaveVideo {}) {
        QueryResult::SaveVideo { state } => state,
        other => panic!("expected SaveVideo view, got {other:?}"),
    }
}

fn drain_save_events(session: &Session, collected: &mut Vec<SaveVideoEvent>) {
    for event in session.drain_events() {
        if let Event::SaveVideo { event } = event {
            collected.push(event);
        }
    }
}

fn wait_for_save_event<F>(
    session: &Session,
    collected: &mut Vec<SaveVideoEvent>,
    timeout: Duration,
    mut pred: F,
) -> bool
where
    F: FnMut(&SaveVideoEvent) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        drain_save_events(session, collected);
        if collected.iter().any(&mut pred) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(15));
    }
}

fn write_fake_yt_dlp(dir: &Path, payload_path: &Path, gate_file: &Path) -> PathBuf {
    let script = dir.join("fake-yt-dlp");
    let body = format!(
        r#"#!/usr/bin/env python3
import json, os, shutil, signal, sys, time

PAYLOAD = {payload:?}
GATE = {gate:?}
args = sys.argv[1:]
url = args[-1]

if "--dump-single-json" in args and "--skip-download" in args:
    if "v=live1" in url:
        print(json.dumps({{"_type": "video", "is_live": True, "title": "Live Stream"}}))
    elif "v=playlist1" in url:
        print(json.dumps({{"_type": "playlist", "entries": [{{"id": "1"}}]}}))
    else:
        print(json.dumps({{"_type": "video", "is_live": False, "title": "Sample Video"}}))
    raise SystemExit(0)

if "-J" in args:
    print(json.dumps({{
        "title": "Sample Video",
        "duration": 12,
        "is_live": "v=live1" in url,
        "url": "http://127.0.0.1:9/unused.mp4",
    }}))
    raise SystemExit(0)

for option in ("--merge-output-format", "--remux-video"):
    if option not in args or args[args.index(option) + 1] != "mkv":
        raise SystemExit("Save Video must request Matroska")
staging = args[args.index("--paths") + 1]
if "v=fail1" in url:
    with open(os.path.join(staging, "media.mkv.part"), "wb") as f:
        f.write(b"partial-before-failure")
    print("OKP-PROGRESS\t2000\t10000\t10000", flush=True)
    sys.stderr.write("ERROR: deterministic download failure\n")
    raise SystemExit(1)

if "v=cancel1" in url:
    with open(os.path.join(staging, "media.mkv.part"), "wb") as f:
        f.write(b"partial-while-waiting")
    print("OKP-PROGRESS\t4500\t10000\t10000", flush=True)
    def handle_term(_sig, _frame):
        raise SystemExit(143)
    signal.signal(signal.SIGTERM, handle_term)
    deadline = time.monotonic() + 600.0
    while time.monotonic() < deadline and not os.path.exists(GATE):
        time.sleep(0.02)
    raise SystemExit(143)

if "v=wrongext1" in url:
    print("OKP-PROGRESS\t5000\t10000\t10000", flush=True)
    out = os.path.join(staging, "media.webm")
    shutil.copyfile(PAYLOAD, out)
    print("OKP-PROGRESS\t10000\t10000\t10000", flush=True)
    print("OKP-OUTPUT\t" + json.dumps(out), flush=True)
    raise SystemExit(0)

print("OKP-PROGRESS\t3500\t10000\t10000", flush=True)
time.sleep(0.03)
print("OKP-PROGRESS\t7000\t10000\t10000", flush=True)
out = os.path.join(staging, "media.mkv")
with open(os.path.join(staging, "media.f140.m4a"), "wb") as f:
    f.write(b"temp-audio-intermediate")
shutil.copyfile(PAYLOAD, out)
print("OKP-PROGRESS\t10000\t10000\t10000", flush=True)
print("OKP-OUTPUT\t" + json.dumps(out), flush=True)
"#,
        payload = payload_path.to_string_lossy(),
        gate = gate_file.to_string_lossy(),
    );
    write_executable(&script, body);
    script
}

#[test]
fn prepare_refuses_idle_local_missing_tooling_and_concurrent_jobs() {
    let temp = unique_temp_dir("okp-save-video-refuse");
    let root = temp.path();
    let (session, engine) = session_with_profile(root);

    // Idle
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::Prepare {
                source_url: None,
                title: None,
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Unavailable { .. }
        }
    ));

    // Local media
    let local_path = root.join("local-movie.mkv");
    let _ = session.dispatch(&open(&local_path.to_string_lossy()));
    loaded(&engine, 120.0);
    assert!(wait_for(|| session.snapshot().status == Status::Playing));
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::Prepare {
                source_url: None,
                title: None,
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Unavailable { .. }
        }
    ));

    // Explicit YouTube URL with yt-dlp missing -> unavailable
    let _ = session.dispatch(&Command::ConfigureUrlResolver {
        mode: UrlResolverMode::Missing,
        executable: None,
        timeout_ms: None,
    });
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::Prepare {
                source_url: Some("https://www.youtube.com/watch?v=oksave1".to_owned()),
                title: Some("Sample".to_owned()),
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Unavailable { message }
        } if message.contains("yt-dlp")
    ));

    // A stream manifest is saved through yt-dlp like any other online video (as the
    // Linux player does): without yt-dlp it is refused for that reason, not as a playlist.
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::Prepare {
                source_url: Some("http://127.0.0.1:8080/vod.m3u8".to_owned()),
                title: None,
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Unavailable { message }
        } if message.contains("yt-dlp") && !message.contains("playlist")
    ));

    // While one save waits for its destination, another one is refused and the first stays.
    let fake_yt_dlp = write_fake_yt_dlp(root, &root.join("source.mkv"), &root.join("gate"));
    let _ = session.dispatch(&Command::ConfigureUrlResolver {
        mode: UrlResolverMode::Executable,
        executable: Some(fake_yt_dlp.to_string_lossy().into_owned()),
        timeout_ms: Some(UNHURRIED_RESOLVE_MS),
    });
    let prepare = |id: &str| {
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::Prepare {
                source_url: Some(format!("https://www.youtube.com/watch?v={id}")),
                title: Some(id.to_owned()),
            },
        })
    };
    let DispatchResult::SaveVideo {
        result: SaveVideoActionResult::Prepared { job_id, .. },
    } = prepare("oksave1")
    else {
        panic!("the first save was refused");
    };
    assert!(matches!(
        prepare("oksave2"),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Unavailable { message }
        } if message.contains("already open")
    ));
    assert_eq!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::DismissPicker {
                job_id,
                error: None,
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Done {}
        }
    );
}

#[test]
fn stream_manifest_with_tooling_prepares_a_matroska_save() {
    let temp = unique_temp_dir("okp-save-video-manifest");
    let root = temp.path();
    let payload_path = root.join("source.mkv");
    fs::write(&payload_path, b"manifest payload").unwrap();
    let fake_yt_dlp = write_fake_yt_dlp(root, &payload_path, &root.join("gate"));
    let (session, _engine) = session_with_profile(root);
    assert!(matches!(
        session.dispatch(&Command::ConfigureUrlResolver {
            mode: UrlResolverMode::Executable,
            executable: Some(fake_yt_dlp.to_string_lossy().into_owned()),
            timeout_ms: Some(UNHURRIED_RESOLVE_MS),
        }),
        DispatchResult::Applied {}
    ));
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::Prepare {
                source_url: Some("https://video.example.test/vod/master.m3u8".to_owned()),
                title: Some("Stream".to_owned()),
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Prepared { required_extension, .. }
        } if required_extension == "mkv"
    ));
}

#[cfg(unix)]
#[test]
fn yt_dlp_download_reports_progress_publishes_atomically_and_preserves_original_url() {
    let temp = unique_temp_dir("okp-save-video-ytdlp");
    let root = temp.path();
    let payload_path = root.join("source.mkv");
    let payload = vec![0x42u8; 32 * 1024];
    fs::write(&payload_path, &payload).unwrap();
    let gate_file = root.join("gate");
    let fake_yt_dlp = write_fake_yt_dlp(root, &payload_path, &gate_file);

    let (session, _engine) = session_with_profile(root);
    assert!(matches!(
        session.dispatch(&Command::ConfigureUrlResolver {
            mode: UrlResolverMode::Executable,
            executable: Some(fake_yt_dlp.to_string_lossy().into_owned()),
            timeout_ms: Some(UNHURRIED_RESOLVE_MS),
        }),
        DispatchResult::Applied {}
    ));

    let url = "https://www.youtube.com/watch?v=oksave1";
    let job_id = match session.dispatch(&Command::SaveVideo {
        action: SaveVideoAction::Prepare {
            source_url: Some(url.to_owned()),
            title: Some("Loopback: Sample/Video".to_owned()),
        },
    }) {
        DispatchResult::SaveVideo {
            result:
                SaveVideoActionResult::Prepared {
                    job_id,
                    original_url,
                    suggested_filename,
                    required_extension,
                    from_cache,
                    ..
                },
        } => {
            assert_eq!(original_url, url);
            assert_eq!(suggested_filename, "Loopback Sample Video.mkv");
            assert_eq!(required_extension, "mkv");
            assert!(!from_cache);
            job_id
        }
        other => panic!("expected Prepared, got {other:?}"),
    };

    // Prepared result is NOT completed yet and creates no file.
    let view = save_view(&session);
    assert_eq!(view.phase, SaveVideoPhase::AwaitingDestination);
    assert_eq!(view.current_saved_path, None);
    let dest_dir = root.join("dest");
    fs::create_dir_all(&dest_dir).unwrap();
    let wrong_target = dest_dir.join("Loopback.mp4");
    let final_target = dest_dir.join("Loopback Sample Video.mkv");

    // Wrong extension -> ChooseAgain keeps prepared state alive.
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::ConfirmDestination {
                job_id,
                path: wrong_target.to_string_lossy().into_owned(),
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::ChooseAgain { required_extension, .. }
        } if required_extension == "mkv"
    ));
    assert!(!wrong_target.exists());

    // Confirm valid .mkv target -> starts download.
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::ConfirmDestination {
                job_id,
                path: final_target.to_string_lossy().into_owned(),
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Started { job_id: started }
        } if started == job_id
    ));

    let mut events = Vec::new();
    assert!(
        wait_for_save_event(&session, &mut events, WAIT_LIMIT, |ev| {
            matches!(ev, SaveVideoEvent::Saved { .. })
        }),
        "expected Saved event, got {events:?}"
    );

    assert!(
        events.iter().any(|ev| matches!(
            ev,
            SaveVideoEvent::Progress {
                phase: SaveVideoPhase::Downloading,
                ..
            }
        )),
        "expected downloading progress event: {events:?}"
    );
    let saved = events
        .iter()
        .find_map(|ev| match ev {
            SaveVideoEvent::Saved {
                original_url,
                path,
                extension,
                bytes,
                recorded_mapping,
                ..
            } => Some((original_url, path, extension, *bytes, *recorded_mapping)),
            _ => None,
        })
        .expect("saved event");
    assert_eq!(saved.0, url);
    assert_eq!(PathBuf::from(saved.1), final_target);
    assert_eq!(saved.2, "mkv");
    assert_eq!(saved.3, payload.len() as u64);
    assert!(saved.4);
    assert_eq!(fs::read(&final_target).unwrap(), payload);

    // No staging directories or partial files left behind in dest_dir.
    let remaining: Vec<String> = fs::read_dir(&dest_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(remaining, vec!["Loopback Sample Video.mkv".to_owned()]);

    // saved-videos.json records original URL identity (never local path as key).
    let index_raw = fs::read_to_string(root.join("data/saved-videos.json")).unwrap();
    let index = SavedVideoIndex::load(&index_raw).unwrap();
    assert_eq!(index.saved_path(url), Some(final_target.as_path()));
    assert_eq!(index.saved_path(&final_target.to_string_lossy()), None);
}

#[cfg(unix)]
#[test]
fn cancellation_and_failure_clean_only_owned_partials_and_preserve_unrelated_files() {
    let temp = unique_temp_dir("okp-save-video-cancel-fail");
    let root = temp.path();
    let payload_path = root.join("source.mkv");
    fs::write(&payload_path, vec![0x33u8; 8 * 1024]).unwrap();
    let gate_file = root.join("gate");
    let fake_yt_dlp = write_fake_yt_dlp(root, &payload_path, &gate_file);

    let (session, _engine) = session_with_profile(root);
    let _ = session.dispatch(&Command::ConfigureUrlResolver {
        mode: UrlResolverMode::Executable,
        executable: Some(fake_yt_dlp.to_string_lossy().into_owned()),
        timeout_ms: Some(UNHURRIED_RESOLVE_MS),
    });

    let dest_dir = root.join("dest");
    fs::create_dir_all(&dest_dir).unwrap();
    let unrelated_partial = dest_dir.join(".user-note.mkv.partial");
    let unrelated_file = dest_dir.join("keep-me.txt");
    fs::write(&unrelated_partial, b"keep-partial").unwrap();
    fs::write(&unrelated_file, b"keep-file").unwrap();

    // 1. Mid-download cancel
    let cancel_target = dest_dir.join("Canceled.mkv");
    let job_id = match session.dispatch(&Command::SaveVideo {
        action: SaveVideoAction::Prepare {
            source_url: Some("https://www.youtube.com/watch?v=cancel1".to_owned()),
            title: Some("Canceled".to_owned()),
        },
    }) {
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Prepared { job_id, .. },
        } => job_id,
        other => panic!("expected Prepared, got {other:?}"),
    };
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::ConfirmDestination {
                job_id,
                path: cancel_target.to_string_lossy().into_owned(),
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Started { .. }
        }
    ));

    let mut events = Vec::new();
    assert!(
        wait_for_save_event(&session, &mut events, WAIT_LIMIT, |ev| {
            matches!(
                ev,
                SaveVideoEvent::Progress {
                    percent: Some(45),
                    ..
                }
            )
        }),
        "expected 45% progress before cancel, got {events:?}"
    );
    assert!(
        !cancel_target.exists(),
        "target must not exist mid-download"
    );

    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::Cancel {
                job_id: Some(job_id),
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Done {}
        }
    ));
    assert!(
        wait_for_save_event(&session, &mut events, WAIT_LIMIT, |ev| {
            matches!(ev, SaveVideoEvent::Canceled { job_id: id, .. } if *id == job_id)
        }),
        "expected Canceled event, got {events:?}"
    );
    assert!(!cancel_target.exists());
    assert_eq!(fs::read(&unrelated_partial).unwrap(), b"keep-partial");
    assert_eq!(fs::read(&unrelated_file).unwrap(), b"keep-file");
    let leftovers: Vec<_> = fs::read_dir(&dest_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".ok-player-save-download-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "owned staging must be removed: {leftovers:?}"
    );

    // 2. Deterministic download failure
    let fail_target = dest_dir.join("Failed.mkv");
    let fail_job = match session.dispatch(&Command::SaveVideo {
        action: SaveVideoAction::Prepare {
            source_url: Some("https://www.youtube.com/watch?v=fail1".to_owned()),
            title: Some("Failed".to_owned()),
        },
    }) {
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Prepared { job_id, .. },
        } => job_id,
        other => panic!("expected Prepared, got {other:?}"),
    };
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::ConfirmDestination {
                job_id: fail_job,
                path: fail_target.to_string_lossy().into_owned(),
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Started { .. }
        }
    ));
    events.clear();
    assert!(
        wait_for_save_event(&session, &mut events, WAIT_LIMIT, |ev| {
            matches!(ev, SaveVideoEvent::Failed { job_id: id, .. } if *id == fail_job)
        }),
        "expected Failed event, got {events:?}"
    );
    assert!(!fail_target.exists());
    assert_eq!(fs::read(&unrelated_partial).unwrap(), b"keep-partial");
    assert_eq!(fs::read(&unrelated_file).unwrap(), b"keep-file");
    assert!(!root.join("data/saved-videos.json").exists());
}

#[cfg(unix)]
#[test]
fn private_session_saves_file_without_writing_url_mapping_or_touching_cache() {
    let temp = unique_temp_dir("okp-save-video-private");
    let root = temp.path();
    let payload_path = root.join("source.mkv");
    let payload = b"private-explicit-save-bytes".to_vec();
    fs::write(&payload_path, &payload).unwrap();
    let gate_file = root.join("gate");
    let fake_yt_dlp = write_fake_yt_dlp(root, &payload_path, &gate_file);

    let (session, _engine) = session_with_profile(root);
    let _ = session.dispatch(&Command::ConfigureUrlResolver {
        mode: UrlResolverMode::Executable,
        executable: Some(fake_yt_dlp.to_string_lossy().into_owned()),
        timeout_ms: Some(UNHURRIED_RESOLVE_MS),
    });

    // Enable Private Session BEFORE prepare
    let _ = session.dispatch(&Command::History {
        action: HistoryAction::SetPrivate { enabled: true },
    });

    let dest_dir = root.join("dest");
    fs::create_dir_all(&dest_dir).unwrap();
    let target = dest_dir.join("Private.mkv");
    let url = "https://www.youtube.com/watch?v=okprivate1";

    let job_id = match session.dispatch(&Command::SaveVideo {
        action: SaveVideoAction::Prepare {
            source_url: Some(url.to_owned()),
            title: Some("Private".to_owned()),
        },
    }) {
        DispatchResult::SaveVideo {
            result:
                SaveVideoActionResult::Prepared {
                    job_id, from_cache, ..
                },
        } => {
            assert!(!from_cache);
            job_id
        }
        other => panic!("expected Prepared, got {other:?}"),
    };
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::ConfirmDestination {
                job_id,
                path: target.to_string_lossy().into_owned(),
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Started { .. }
        }
    ));

    let mut events = Vec::new();
    assert!(
        wait_for_save_event(&session, &mut events, WAIT_LIMIT, |ev| {
            matches!(
                ev,
                SaveVideoEvent::Saved {
                    recorded_mapping: false,
                    ..
                }
            )
        }),
        "expected Saved with recorded_mapping=false, got {events:?}"
    );
    assert_eq!(fs::read(&target).unwrap(), payload);
    assert!(!root.join("data/saved-videos.json").exists());
    assert!(!root.join("cache/replay-cache").exists());
    assert_eq!(save_view(&session).current_saved_path, None);

    // A private session hides the history, so look at the file it would be in.
    drop(session);
    assert!(
        !root
            .join("data")
            .join(crate::history::HISTORY_FILE_NAME)
            .exists()
    );
}

#[test]
fn ready_replay_cache_exports_without_re_downloading_and_preserves_extension() {
    let temp = unique_temp_dir("okp-save-video-cache-hit");
    let root = temp.path();
    let cache_root = root.join("cache/replay-cache");
    let cache = ReplayCache::open(&cache_root, 1024 * 1024).unwrap();
    let url = "https://video.example.test/watch/cached.webm";
    let staging = cache
        .begin_download_for_format(url, DownloadJobId(1), None)
        .unwrap();
    let staged_file = staging
        .download_target()
        .staging_directory
        .join("media.webm");
    let payload = b"cached-webm-bytes-from-replay-cache".to_vec();
    fs::write(&staged_file, &payload).unwrap();
    cache
        .complete_download(
            staging,
            DownloadedMedia::new(staged_file, payload.len() as u64).unwrap(),
            1_700_000_000,
        )
        .unwrap();
    drop(cache);

    let (session, _engine) = session_with_profile(root);
    // Disable yt-dlp completely to prove no extractor or network is touched.
    let _ = session.dispatch(&Command::ConfigureUrlResolver {
        mode: UrlResolverMode::Missing,
        executable: None,
        timeout_ms: None,
    });

    let job_id = match session.dispatch(&Command::SaveVideo {
        action: SaveVideoAction::Prepare {
            source_url: Some(url.to_owned()),
            title: Some("Cached Clip".to_owned()),
        },
    }) {
        DispatchResult::SaveVideo {
            result:
                SaveVideoActionResult::Prepared {
                    job_id,
                    suggested_filename,
                    required_extension,
                    from_cache,
                    ..
                },
        } => {
            assert_eq!(suggested_filename, "Cached Clip.webm");
            assert_eq!(required_extension, "webm");
            assert!(from_cache);
            job_id
        }
        other => panic!("expected cache-backed Prepared, got {other:?}"),
    };

    let dest = root.join("dest/Cached Clip.webm");
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::ConfirmDestination {
                job_id,
                path: dest.to_string_lossy().into_owned(),
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Started { .. }
        }
    ));

    let mut events = Vec::new();
    assert!(
        wait_for_save_event(&session, &mut events, WAIT_LIMIT, |ev| {
            matches!(ev, SaveVideoEvent::Saved { extension, .. } if extension == "webm")
        }),
        "expected Saved(.webm), got {events:?}"
    );
    assert_eq!(fs::read(&dest).unwrap(), payload);
}

/// The cached copy went bad on the disk, which only reading all of it shows.
#[cfg(unix)]
#[test]
fn a_damaged_cached_copy_fails_one_save_and_the_next_one_downloads() {
    let temp = unique_temp_dir("okp-save-video-cache-damaged");
    let root = temp.path();
    let cache = ReplayCache::open(root.join("cache/replay-cache"), 1024 * 1024).unwrap();
    let url = "https://video.example.test/watch/cached.webm";
    let staging = cache
        .begin_download_for_format(url, DownloadJobId(1), None)
        .unwrap();
    let staged = staging
        .download_target()
        .staging_directory
        .join("media.webm");
    let good = b"cached-webm-bytes-from-replay-cache";
    fs::write(&staged, good).unwrap();
    let fingerprint = okp_core::replay_handoff::compute_content_fingerprint(&staged).unwrap();
    let copy = cache
        .complete_download_with_metadata(
            staging,
            DownloadedMedia::new(staged, good.len() as u64).unwrap(),
            1_700_000_000,
            Some(fingerprint),
            None,
        )
        .unwrap()
        .path;
    drop(cache);
    let modified = fs::metadata(&copy).unwrap().modified().unwrap();
    fs::write(&copy, vec![b'?'; good.len()]).unwrap();
    fs::File::options()
        .write(true)
        .open(&copy)
        .unwrap()
        .set_modified(modified)
        .unwrap();

    let (session, _engine) = session_with_profile(root);
    let payload_path = root.join("source.mkv");
    fs::write(&payload_path, b"downloaded again").unwrap();
    let fake_yt_dlp = write_fake_yt_dlp(root, &payload_path, &root.join("gate"));
    let _ = session.dispatch(&Command::ConfigureUrlResolver {
        mode: UrlResolverMode::Executable,
        executable: Some(fake_yt_dlp.to_string_lossy().into_owned()),
        timeout_ms: Some(UNHURRIED_RESOLVE_MS),
    });
    // Whether the save took the cached copy, and how it ended.
    let save = |name: &str| {
        let DispatchResult::SaveVideo {
            result:
                SaveVideoActionResult::Prepared {
                    job_id, from_cache, ..
                },
        } = session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::Prepare {
                source_url: Some(url.to_owned()),
                title: Some("Clip".to_owned()),
            },
        })
        else {
            panic!("{name} was refused");
        };
        let _ = session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::ConfirmDestination {
                job_id,
                path: root.join(name).to_string_lossy().into_owned(),
            },
        });
        let mut events = Vec::new();
        wait_for_save_event(&session, &mut events, WAIT_LIMIT, |event| {
            matches!(
                event,
                SaveVideoEvent::Saved { .. } | SaveVideoEvent::Failed { .. }
            )
        });
        (from_cache, events.pop())
    };

    let first = save("Clip.webm");
    assert!(
        matches!(&first, (true, Some(SaveVideoEvent::Failed { .. }))),
        "{first:?}"
    );
    assert!(!root.join("Clip.webm").exists());

    let second = save("Clip.mkv");
    assert!(
        matches!(&second, (false, Some(SaveVideoEvent::Saved { .. }))),
        "{second:?}"
    );
    assert_eq!(
        fs::read(root.join("Clip.mkv")).unwrap(),
        b"downloaded again"
    );
}

#[cfg(unix)]
#[test]
fn uncached_direct_url_requires_tooling_and_saves_as_matroska() {
    let temp = unique_temp_dir("okp-save-video-direct");
    let root = temp.path();
    let (session, _engine) = session_with_profile(root);
    let direct_url = "http://127.0.0.1:9/clip.mp4";
    let prepare = Command::SaveVideo {
        action: SaveVideoAction::Prepare {
            source_url: Some(direct_url.to_owned()),
            title: Some("Direct Stream".to_owned()),
        },
    };

    let _ = session.dispatch(&Command::ConfigureUrlResolver {
        mode: UrlResolverMode::Missing,
        executable: None,
        timeout_ms: None,
    });
    let result = session.dispatch(&prepare);
    assert!(
        matches!(
            &result,
            DispatchResult::SaveVideo {
                result: SaveVideoActionResult::Unavailable { message }
            } if message.contains("yt-dlp")
        ),
        "uncached Save Video must request the Matroska downloader: {result:?}"
    );

    let payload = b"finalized-matroska-fixture";
    let payload_path = root.join("source.mkv");
    fs::write(&payload_path, payload).unwrap();
    let fake_yt_dlp = write_fake_yt_dlp(root, &payload_path, &root.join("gate"));
    let _ = session.dispatch(&Command::ConfigureUrlResolver {
        mode: UrlResolverMode::Executable,
        executable: Some(fake_yt_dlp.to_string_lossy().into_owned()),
        timeout_ms: Some(UNHURRIED_RESOLVE_MS),
    });
    let job_id = match session.dispatch(&prepare) {
        DispatchResult::SaveVideo {
            result:
                SaveVideoActionResult::Prepared {
                    job_id,
                    suggested_filename,
                    required_extension,
                    from_cache,
                    ..
                },
        } => {
            assert_eq!(suggested_filename, "Direct Stream.mkv");
            assert_eq!(required_extension, "mkv");
            assert!(!from_cache);
            job_id
        }
        other => panic!("expected direct Prepared, got {other:?}"),
    };

    let target = root.join("Direct Stream.mkv");
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::ConfirmDestination {
                job_id,
                path: target.to_string_lossy().into_owned(),
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Started { .. }
        }
    ));

    let mut events = Vec::new();
    assert!(
        wait_for_save_event(&session, &mut events, WAIT_LIMIT, |event| {
            matches!(event, SaveVideoEvent::Saved { original_url, extension, .. }
                if original_url == direct_url && extension == "mkv")
        }),
        "expected Saved(.mkv) for the original direct URL, got {events:?}"
    );
    assert_eq!(fs::read(&target).unwrap(), payload);
}

#[cfg(unix)]
#[test]
fn finalized_extension_mismatch_reuses_staged_media_after_picker_retry() {
    let temp = unique_temp_dir("okp-save-video-finalized-ext");
    let root = temp.path();
    let (session, _engine) = session_with_profile(root);
    let payload_path = root.join("source.webm");
    fs::write(&payload_path, b"completed-webm-bytes").unwrap();
    let gate_file = root.join("gate");
    let fake_yt_dlp = write_fake_yt_dlp(root, &payload_path, &gate_file);
    let _ = session.dispatch(&Command::ConfigureUrlResolver {
        mode: UrlResolverMode::Executable,
        executable: Some(fake_yt_dlp.to_string_lossy().into_owned()),
        timeout_ms: Some(UNHURRIED_RESOLVE_MS),
    });

    let mismatch_job = match session.dispatch(&Command::SaveVideo {
        action: SaveVideoAction::Prepare {
            source_url: Some("https://www.youtube.com/watch?v=wrongext1".to_owned()),
            title: Some("Mismatch".to_owned()),
        },
    }) {
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Prepared { job_id, .. },
        } => job_id,
        other => panic!("expected Prepared, got {other:?}"),
    };
    let mkv_target = root.join("Mismatch.mkv");
    let webm_target = root.join("Mismatch.webm");
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::ConfirmDestination {
                job_id: mismatch_job,
                path: mkv_target.to_string_lossy().into_owned(),
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Started { .. }
        }
    ));
    let mut events = Vec::new();
    assert!(
        wait_for_save_event(&session, &mut events, WAIT_LIMIT, |ev| {
            matches!(ev, SaveVideoEvent::ChooseAgain { required_extension, .. } if required_extension == "webm")
        }),
        "expected ChooseAgain(.webm), got {events:?}"
    );
    assert!(!mkv_target.exists());

    fs::remove_file(fake_yt_dlp).unwrap();
    // The matching destination can still be published from staged output.
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::ConfirmDestination {
                job_id: mismatch_job,
                path: webm_target.to_string_lossy().into_owned(),
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Started { .. }
        }
    ));
    assert!(
        wait_for_save_event(&session, &mut events, WAIT_LIMIT, |ev| {
            matches!(ev, SaveVideoEvent::Saved { extension, .. } if extension == "webm")
        }),
        "expected Saved(.webm), got {events:?}"
    );
    assert_eq!(fs::read(&webm_target).unwrap(), b"completed-webm-bytes");
}

#[cfg(unix)]
#[test]
fn mid_job_private_toggle_suppresses_saved_mapping_while_keeping_file() {
    let temp = unique_temp_dir("okp-save-video-mid-private");
    let root = temp.path();
    let payload_path = root.join("source.mkv");
    let payload = b"mid-job-private-bytes".to_vec();
    fs::write(&payload_path, &payload).unwrap();
    let gate_file = root.join("gate");
    // Use a fake yt-dlp that waits for gate_file before completing so we can toggle Private mid-job.
    let script = root.join("fake-yt-dlp-gated");
    write_executable(
        &script,
        format!(
            r#"#!/usr/bin/env python3
import json, os, shutil, sys, time
args = sys.argv[1:]
if "--dump-single-json" in args and "--skip-download" in args:
    print(json.dumps({{"_type": "video", "is_live": False, "title": "Gated"}}))
    raise SystemExit(0)
for option in ("--merge-output-format", "--remux-video"):
    if option not in args or args[args.index(option) + 1] != "mkv":
        raise SystemExit("Save Video must request Matroska")
staging = args[args.index("--paths") + 1]
print("OKP-PROGRESS\t5000\t10000\t10000", flush=True)
deadline = time.monotonic() + 600.0
while time.monotonic() < deadline and not os.path.exists({gate:?}):
    time.sleep(0.02)
out = os.path.join(staging, "media.mkv")
shutil.copyfile({payload:?}, out)
print("OKP-OUTPUT\t" + json.dumps(out), flush=True)
"#,
            gate = gate_file.to_string_lossy(),
            payload = payload_path.to_string_lossy(),
        ),
    );

    let (session, _engine) = session_with_profile(root);
    let _ = session.dispatch(&Command::ConfigureUrlResolver {
        mode: UrlResolverMode::Executable,
        executable: Some(script.to_string_lossy().into_owned()),
        timeout_ms: Some(UNHURRIED_RESOLVE_MS),
    });

    let job_id = match session.dispatch(&Command::SaveVideo {
        action: SaveVideoAction::Prepare {
            source_url: Some("https://www.youtube.com/watch?v=midpriv".to_owned()),
            title: Some("Gated".to_owned()),
        },
    }) {
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Prepared { job_id, .. },
        } => job_id,
        other => panic!("expected Prepared, got {other:?}"),
    };
    let dest = root.join("dest/Gated.mkv");
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::ConfirmDestination {
                job_id,
                path: dest.to_string_lossy().into_owned(),
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Started { .. }
        }
    ));

    let mut events = Vec::new();
    assert!(wait_for_save_event(
        &session,
        &mut events,
        WAIT_LIMIT,
        |ev| matches!(
            ev,
            SaveVideoEvent::Progress {
                percent: Some(50),
                ..
            }
        )
    ));

    // Toggle Private Session ON while the download is in flight, then let it finish.
    let _ = session.dispatch(&Command::History {
        action: HistoryAction::SetPrivate { enabled: true },
    });
    fs::write(&gate_file, b"go").unwrap();

    assert!(
        wait_for_save_event(&session, &mut events, WAIT_LIMIT, |ev| {
            matches!(
                ev,
                SaveVideoEvent::Saved {
                    recorded_mapping: false,
                    ..
                }
            )
        }),
        "expected Saved with recorded_mapping=false after mid-job Private toggle, got {events:?}"
    );
    assert_eq!(fs::read(&dest).unwrap(), payload);
    assert!(
        !root.join("data/saved-videos.json").exists(),
        "mid-job Private toggle must suppress saved-videos.json creation"
    );
}

#[cfg(unix)]
#[test]
fn replay_cache_disabled_skips_cache_export_but_still_records_saved_mapping() {
    let temp = unique_temp_dir("okp-save-video-replay-disabled");
    let root = temp.path();

    // Seed an otherwise eligible replay-cache entry so the test proves replay-cache
    // isolation still blocks cache export when the replay cache is disabled.
    let cache_root = root.join("cache/replay-cache");
    let cache = ReplayCache::open(&cache_root, 1024 * 1024).unwrap();
    let url = "https://www.youtube.com/watch?v=oksave1";
    let staging = cache
        .begin_download_for_format(url, DownloadJobId(1), None)
        .unwrap();
    let staged_file = staging
        .download_target()
        .staging_directory
        .join("media.webm");
    fs::write(&staged_file, b"cached-webm-must-not-be-used").unwrap();
    cache
        .complete_download(
            staging,
            DownloadedMedia::new(staged_file, 28).unwrap(),
            1_700_000_000,
        )
        .unwrap();
    drop(cache);

    let payload_path = root.join("source.mkv");
    let payload = b"fresh-download-matroska-bytes".to_vec();
    fs::write(&payload_path, &payload).unwrap();
    let fake_yt_dlp = write_fake_yt_dlp(root, &payload_path, &root.join("gate"));

    let (session, _engine) = session_with_profile(root);
    assert!(matches!(
        session.dispatch(&Command::ConfigureUrlResolver {
            mode: UrlResolverMode::Executable,
            executable: Some(fake_yt_dlp.to_string_lossy().into_owned()),
            timeout_ms: Some(UNHURRIED_RESOLVE_MS),
        }),
        DispatchResult::Applied {}
    ));
    assert!(matches!(
        session.dispatch(&Command::ReplayCache {
            action: ReplayCacheAction::SetEnabled { enabled: false },
        }),
        DispatchResult::Applied {}
    ));

    let job_id = match session.dispatch(&Command::SaveVideo {
        action: SaveVideoAction::Prepare {
            source_url: Some(url.to_owned()),
            title: Some("Loopback Save Fixture".to_owned()),
        },
    }) {
        DispatchResult::SaveVideo {
            result:
                SaveVideoActionResult::Prepared {
                    job_id,
                    required_extension,
                    from_cache,
                    ..
                },
        } => {
            assert!(
                !from_cache,
                "disabled replay cache must not export from replay cache"
            );
            assert_eq!(required_extension, "mkv");
            job_id
        }
        other => panic!("expected Prepared, got {other:?}"),
    };

    let dest = root.join("dest/Loopback Save Fixture.mkv");
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    assert!(matches!(
        session.dispatch(&Command::SaveVideo {
            action: SaveVideoAction::ConfirmDestination {
                job_id,
                path: dest.to_string_lossy().into_owned(),
            },
        }),
        DispatchResult::SaveVideo {
            result: SaveVideoActionResult::Started { .. }
        }
    ));

    let mut events = Vec::new();
    assert!(
        wait_for_save_event(&session, &mut events, WAIT_LIMIT, |ev| {
            matches!(ev, SaveVideoEvent::Saved { .. })
        }),
        "expected Saved event, got {events:?}"
    );
    let recorded_mapping = events
        .iter()
        .find_map(|ev| match ev {
            SaveVideoEvent::Saved {
                recorded_mapping, ..
            } => Some(*recorded_mapping),
            _ => None,
        })
        .expect("saved event");
    assert!(
        recorded_mapping,
        "disabling replay cache (not Private Session) must still record saved-videos.json mapping"
    );
    assert_eq!(fs::read(&dest).unwrap(), payload);

    let index_raw = fs::read_to_string(root.join("data/saved-videos.json"))
        .expect("saved-videos.json must be written when Private Session is off");
    let index = SavedVideoIndex::load(&index_raw).unwrap();
    assert_eq!(index.saved_path(url), Some(dest.as_path()));
}

/// #812: the session offers its own running cache download to a Save.
#[cfg(unix)]
#[test]
fn a_save_joins_the_running_replay_download_of_its_video() {
    let temp = unique_temp_dir("okp-save-video-share");
    let root = temp.path();
    let payload_path = root.join("source.mkv");
    fs::write(&payload_path, b"payload").unwrap();
    let fake_yt_dlp = write_fake_yt_dlp(root, &payload_path, &root.join("gate"));
    let (session, _engine) = session_with_profile(root);
    let _ = session.dispatch(&Command::ConfigureUrlResolver {
        mode: UrlResolverMode::Executable,
        executable: Some(fake_yt_dlp.to_string_lossy().into_owned()),
        timeout_ms: Some(UNHURRIED_RESOLVE_MS),
    });
    let url = "https://www.youtube.com/watch?v=oksave1";
    let selector = {
        let mut state = lock(&session.shared.state);
        let selector = state.url_resolver.select_format_for(url);
        state
            .replay_cache
            .begin_test_download(url, Some(&selector), None);
        selector
    };
    let joinable = || {
        lock(&session.shared.state)
            .replay_cache
            .share_download(url, Some(&selector))
            .is_some()
    };
    assert!(joinable());

    let DispatchResult::SaveVideo {
        result:
            SaveVideoActionResult::Prepared {
                job_id,
                required_extension,
                ..
            },
    } = session.dispatch(&Command::SaveVideo {
        action: SaveVideoAction::Prepare {
            source_url: Some(url.to_owned()),
            title: None,
        },
    })
    else {
        panic!("the save was refused");
    };
    assert_eq!(required_extension, "mkv");
    assert!(!joinable(), "the save has the place");
    let _ = session.dispatch(&Command::SaveVideo {
        action: SaveVideoAction::DismissPicker {
            job_id,
            error: None,
        },
    });
    assert!(joinable(), "a dismissed chooser gives it up");
}

/// #812: a Save that begins in a private session downloads by itself, also when the cache has
/// a download of the same video, and tells nobody where the file went.
#[cfg(unix)]
#[test]
fn a_private_save_downloads_by_itself_and_leaves_no_record() {
    let temp = unique_temp_dir("okp-save-video-share-private");
    let root = temp.path();
    let payload_path = root.join("source.mkv");
    fs::write(&payload_path, b"payload").unwrap();
    let fake_yt_dlp = write_fake_yt_dlp(root, &payload_path, &root.join("gate"));
    let (session, _engine) = session_with_profile(root);
    let _ = session.dispatch(&Command::ConfigureUrlResolver {
        mode: UrlResolverMode::Executable,
        executable: Some(fake_yt_dlp.to_string_lossy().into_owned()),
        timeout_ms: Some(UNHURRIED_RESOLVE_MS),
    });
    let _ = session.dispatch(&Command::History {
        action: HistoryAction::SetPrivate { enabled: true },
    });
    let url = "https://www.youtube.com/watch?v=oksave1";
    {
        let mut state = lock(&session.shared.state);
        let selector = state.url_resolver.select_format_for(url);
        state
            .replay_cache
            .begin_test_download(url, Some(&selector), None);
    }
    let DispatchResult::SaveVideo {
        result: SaveVideoActionResult::Prepared { job_id, .. },
    } = session.dispatch(&Command::SaveVideo {
        action: SaveVideoAction::Prepare {
            source_url: Some(url.to_owned()),
            title: None,
        },
    })
    else {
        panic!("the save was refused");
    };
    assert_eq!(
        lock(&session.shared.state)
            .replay_cache
            .test_download_shared(),
        Some(false)
    );

    let target = root.join("Private.mkv");
    let _ = session.dispatch(&Command::SaveVideo {
        action: SaveVideoAction::ConfirmDestination {
            job_id,
            path: target.to_string_lossy().into_owned(),
        },
    });
    let mut events = Vec::new();
    assert!(
        wait_for_save_event(&session, &mut events, WAIT_LIMIT, |event| matches!(
            event,
            SaveVideoEvent::Saved {
                recorded_mapping: false,
                ..
            }
        )),
        "{events:?}"
    );
    assert_eq!(fs::read(&target).unwrap(), b"payload");
    assert!(!root.join("data/saved-videos.json").exists());
}
