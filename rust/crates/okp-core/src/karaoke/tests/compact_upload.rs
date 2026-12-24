use super::*;
use crate::clip_export::discover_ffmpeg;
use std::process::Command;

fn check_upload(seconds: u32, expect_retry: bool) {
    let Some(ffmpeg) = discover_ffmpeg(&Default::default()) else {
        eprintln!("skipping real audio conversion without FFmpeg");
        return;
    };
    let (dir, _, cache, _) = fixture();
    let media = dir.path().join("Песня.FLAC");
    let captured = dir.path().join("posted.m4a");
    let noise = format!("anoisesrc=sample_rate=96000:duration={seconds}:seed=13");
    assert!(
        Command::new(&ffmpeg)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &noise,
                "-ac",
                "2",
                "-sample_fmt",
                "s32",
                "-metadata",
                "artist=Test artist",
                "-metadata",
                "title=Test song",
                "-metadata",
                "album=Test album",
                "-metadata",
                "comment=Private note",
                "-f",
                "flac"
            ])
            .arg(&media)
            .status()
            .unwrap()
            .success()
    );
    let key = cache_key(&media).unwrap();
    let original = media.metadata().unwrap().len();
    let stub = Stub {
        upload_limit: Some(u64::from(seconds) * 45_000),
        capture: Some(captured.clone()),
        ..Stub::default()
    };
    *stub.upload.lock().unwrap() = Some(job("completed", "null"));
    stub.downloads.lock().unwrap().push((
        INSTRUMENTAL_ARTIFACT.into(),
        200,
        b"instrumental".to_vec(),
    ));
    let config = config();
    let mut request = KaraokeJobRequest {
        media: &media,
        title: Some("Test song"),
        config: &config,
        cache: &cache,
        cache_key: &key,
        allow_network: false,
        ffmpeg: None,
    };
    let cancel = AtomicBool::new(false);
    let offline = || panic!("no upload or conversion expected");
    assert_eq!(
        run_job(&request, &stub, &cancel, &|_| {}, &|_| offline()),
        Err(KaraokeFailure::Private)
    );
    request.allow_network = true;
    let stems = run_job(&request, &stub, &cancel, &|_| {}, &|_| {}).expect("compact upload");
    let uploads = stub.uploads.lock().unwrap().clone();
    assert_eq!(uploads.len(), if expect_retry { 2 } else { 1 });
    if expect_retry {
        assert_eq!(uploads[0], media);
    }
    let posted = uploads.last().unwrap();
    assert_eq!(posted.extension().unwrap(), "m4a");
    assert!(!posted.exists(), "remove the temporary file after upload");
    assert_eq!(cache_key(&media).unwrap(), key);
    assert!(
        stub.log
            .lock()
            .unwrap()
            .first()
            .unwrap()
            .ends_with("title=Test song")
    );
    let bytes = fs::read(&captured).unwrap();
    println!(
        "{seconds}s 24-bit FLAC {original} bytes -> {} bytes, {} POST(s)",
        bytes.len(),
        uploads.len()
    );
    let contents = String::from_utf8_lossy(&bytes);
    for tag in ["Test artist", "Test song", "Test album", "mp4a"] {
        assert!(contents.contains(tag), "{tag}");
    }
    assert!(!contents.contains("Private note"));
    let decoded = Command::new(ffmpeg)
        .args(["-v", "error", "-xerror", "-i"])
        .arg(captured)
        .args(["-f", "s16le", "pipe:1"])
        .output()
        .unwrap();
    assert!(decoded.status.success());
    assert!((decoded.stdout.len() / 4).abs_diff(seconds as usize * 44100) <= 1024);
    request.allow_network = false;
    assert_eq!(
        run_job(&request, &stub, &cancel, &|_| {}, &|_| offline()).unwrap(),
        stems
    );
    assert_eq!(*stub.uploads.lock().unwrap(), uploads);
}

#[test]
fn compact_flac_before_large_upload() {
    check_upload(32, false);
}

#[test]
fn compact_smaller_flac_once_after_413() {
    check_upload(2, true);
}

#[test]
#[ignore = "full-length high-resolution audio smoke test"]
fn compact_full_length_flac() {
    check_upload(352, false);
}

#[test]
fn wav_retry_is_bounded_and_drops_the_copy_even_on_rejection() {
    let Some(ffmpeg) = discover_ffmpeg(&Default::default()) else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("music.WAV");
    assert!(
        Command::new(ffmpeg)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=2",
                "-ac",
                "2"
            ])
            .arg(&wav)
            .status()
            .unwrap()
            .success()
    );
    let data = fs::read(&wav).unwrap();
    let posted = Mutex::new(Vec::new());
    let response = upload::send(&wav, None, &AtomicBool::new(false), &|_| {}, |path| {
        assert!(path.exists());
        posted.lock().unwrap().push(path.to_owned());
        Ok(reply(413, "").unwrap())
    })
    .unwrap();
    assert_eq!(response.status, 413);
    let files = posted.into_inner().unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0], wav);
    assert_eq!(files[1].extension().unwrap(), "m4a");
    assert!(!files[1].exists());
    assert_eq!(fs::read(wav).unwrap(), data);
}

#[test]
fn do_not_repost_after_an_ambiguous_failure_or_denial() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("track.flac");
    fs::write(&file, b"short").unwrap();
    for code in [401, 429, 500] {
        let response = upload::send(
            &file,
            None,
            &AtomicBool::new(false),
            &|_| panic!("no retry"),
            |path| {
                assert_eq!(path, file);
                Ok(reply(code, "").unwrap())
            },
        )
        .unwrap();
        assert_eq!(response.status, code);
    }
    let error = upload::send(
        &file,
        None,
        &AtomicBool::new(false),
        &|_| panic!("no retry"),
        |_| Err(KaraokeFailure::TimedOut),
    );
    assert_eq!(error, Err(KaraokeFailure::TimedOut));
}

#[test]
fn cancellation_during_preparation_never_posts_the_source() {
    if discover_ffmpeg(&Default::default()).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("track.flac");
    File::create(&file).unwrap().set_len(12 << 20).unwrap();
    let cancel = AtomicBool::new(false);
    let result = upload::send(
        &file,
        None,
        &cancel,
        &|event| {
            assert_eq!(event, KaraokeProgress::PreparingAudio);
            cancel.store(true, Ordering::Release);
        },
        |_| panic!("cancelled before upload"),
    );
    assert_eq!(result, Err(KaraokeFailure::Cancelled));
    assert!(matches!(
        upload::send(&file, None, &AtomicBool::new(false), &|_| {}, |_| panic!(
            "never post a broken source"
        )),
        Err(KaraokeFailure::Preparation(_))
    ));
}
