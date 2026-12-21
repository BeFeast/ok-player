use super::*;

const HEAD: &str = "Content-Range: bytes 0-0/7\r\nETag: \"one\"\r\n";
fn replies() -> Vec<(u16, Vec<u8>, &'static str)> {
    vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, playback_info(ID), ""),
        (206, vec![0], HEAD),
    ]
}

#[test]
fn transport_export_is_available_for_an_open_original_and_rechecks_download_rights() {
    for container in ["ts", "m2ts", "mpegts"] {
        let mut data = replies();
        data[2].1 = json!({"MediaSources":[{
            "Id":ID,"Container":container,"Protocol":"File","SupportsDirectPlay":true
        }]})
        .to_string()
        .into_bytes();
        data.push((403, vec![], ""));
        let (address, calls) = serve_with_headers(data);
        let mut client = signed_in(&address);
        let offer = request(&mut client, json!({"action":"play","id":ID}));
        let location = offer["stream"].as_str().unwrap();
        let reader = DirectStream::open(location).unwrap();
        let clip = ClipSource::current(location).expect("TS should allow clip selection");
        assert_eq!(clip.demuxer(), "mpegts");
        let mut out = tempfile::tempfile().unwrap();
        assert!(
            clip.stage(&mut out, 1., 3., || false)
                .unwrap_err()
                .contains("permission")
        );
        assert_eq!(out.metadata().unwrap().len(), 0);
        assert!(
            calls.join().unwrap()[4]
                .line
                .contains(&format!("/Items/{ID}/Download "))
        );
        drop(reader);
        assert!(!clip.is_current());
    }
}

#[test]
fn clip_requires_download_rights_and_a_live_playback() {
    let mut data = replies();
    data.extend([
        (403, vec![], ""),
        (206, vec![0], HEAD),
        (
            206,
            b"example".to_vec(),
            "Content-Range: bytes 0-6/7\r\nETag: \"one\"\r\n",
        ),
    ]);
    let (address, calls) = serve_with_headers(data);
    let mut client = signed_in(&address);
    let offer = request(&mut client, json!({"action":"play","id":ID}));
    let location = offer["stream"].as_str().unwrap();
    assert!(ClipSource::current(location).is_none());
    let reader = DirectStream::open(location).unwrap();
    let clip = ClipSource::current(location).unwrap();
    let mut out = tempfile::NamedTempFile::new().unwrap();
    assert!(clip.stage(out.as_file_mut(), 1., 3., || true).is_err());
    assert!(
        clip.stage(out.as_file_mut(), 1., 3., || false)
            .unwrap_err()
            .contains("permission")
    );
    assert_eq!(out.as_file().metadata().unwrap().len(), 0);
    assert_eq!(clip.stage(out.as_file_mut(), 1., 3., || false), Ok(7));
    assert_eq!(std::fs::read(out.path()).unwrap(), b"example");
    assert!(reader.size() == 7 && clip.is_current());
    drop(reader);
    assert!(!clip.is_current());
    assert!(ClipSource::current(location).is_none());
    let log = calls.join().unwrap();
    assert!(log[4].line.contains(&format!("/Items/{ID}/Download ")));
    assert_eq!(log[4].range, "bytes=0-0");
    assert!(log[6].line.contains("/stream?"));
    assert_eq!(log[6].validator, "\"one\"");
}

#[test]
fn small_movie_uses_one_validated_range_and_reports_the_byte_total() {
    const LEN: usize = 2_097_155;
    let mut data = replies();
    data[3].2 = PROBE;
    data.extend([
        (206, vec![0], PROBE),
        (
            206,
            vec![0xab; LEN],
            "Content-Range: bytes 0-2097154/2097155\r\nETag: \"one\"\r\n",
        ),
    ]);
    let (address, calls) = serve_with_headers(data);
    let mut client = signed_in(&address);
    let offer = request(&mut client, json!({"action":"play","id":ID}));
    let location = offer["stream"].as_str().unwrap();
    let _reader = DirectStream::open(location).unwrap();
    let clip = ClipSource::current(location).unwrap();
    let mut out = tempfile::NamedTempFile::new().unwrap();
    let path = out.path().to_path_buf();
    let mut checked = false;
    let mut progress = Vec::new();
    let result = clip.stage_with_progress(
        out.as_file_mut(),
        1.,
        3.,
        || false,
        || {
            checked = true;
            assert_eq!(std::fs::read(&path).unwrap(), vec![0xab; LEN]);
            Ok(())
        },
        |done, total| progress.push((done, total)),
    );
    let staged = result.unwrap();
    assert_eq!(staged.bytes, LEN as u64);
    assert!(staged.transport_origin.is_none());
    assert!(checked);
    assert_eq!(progress.last(), Some(&(LEN as u64, LEN as u64)));
    assert!(
        progress
            .windows(2)
            .all(|w| w[0].0 < w[1].0 && w[0].1 == w[1].1)
    );
    let log = calls.join().unwrap();
    assert_eq!(log[5].range, "bytes=0-2097154");
    assert_eq!(log[5].validator, "\"one\"");
}

#[test]
fn changed_download_or_logout_aborts_clip_before_video_bytes() {
    let mut data = replies();
    data.extend([(206, vec![0], PROBE), (204, vec![], "")]);
    let (address, calls) = serve_with_headers(data);
    let mut client = signed_in(&address);
    let offer = request(&mut client, json!({"action":"play","id":ID}));
    let location = offer["stream"].as_str().unwrap();
    let _reader = DirectStream::open(location).unwrap();
    let clip = ClipSource::current(location).unwrap();
    let mut out = tempfile::tempfile().unwrap();
    assert!(
        clip.stage(&mut out, 1., 3., || false)
            .unwrap_err()
            .contains("changed")
    );
    request(&mut client, json!({"action":"logout"}));
    assert!(!clip.is_current());
    assert_eq!(out.metadata().unwrap().len(), 0);
    calls.join().unwrap();
}

#[test]
#[ignore = "Requires FFmpeg with libx264 and about 120 MB of temporary space"]
fn real_ffmpeg_sparse_mkv_matches_middle_video_and_audio() {
    check_excerpt("mkv", "matroska");
}

#[test]
#[ignore = "Requires FFmpeg with libx264 and about 120 MB of temporary space"]
fn real_ffmpeg_sparse_mov_matches_middle_video_and_audio() {
    check_excerpt("mov", "mov");
}

fn check_excerpt(extension: &str, demuxer: &str) {
    use crate::clip_export::{ClipExporterConfig, discover_ffmpeg};
    use std::fs::File;
    use std::io::{Seek, SeekFrom};
    use std::path::Path;
    use std::process::Command;

    const START: f64 = 28.35; // Between keyframes, exactly on a 20 fps frame.
    const SECONDS: u64 = 3;
    let ffmpeg = discover_ffmpeg(&ClipExporterConfig::default()).expect("FFmpeg required");
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join(format!("movie.{extension}"));
    let staged = temp.path().join(format!("excerpt.{extension}"));

    // Stereo 192 kHz PCM gives us 92 MB without encoding large video frames.
    // Seeded noise makes the audio hashes sensitive to even a one-sample slip.
    let result = Command::new(&ffmpeg)
        .args(["-nostdin", "-v", "error", "-filter_threads", "1"])
        .args(["-f", "lavfi", "-i", "testsrc2=s=160x96:r=20:d=60"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=sample_rate=192000:duration=60:seed=42",
        ])
        .args(["-c:v", "libx264", "-threads:v", "1", "-preset", "ultrafast"])
        .args(["-g", "40", "-sc_threshold", "0", "-bf", "2"])
        .args([
            "-af",
            "asetnsamples=n=1920:p=0",
            "-c:a",
            "pcm_s32le",
            "-ac",
            "2",
        ])
        .arg(&source)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let mut original = File::open(&source).unwrap();
    let length = original.metadata().unwrap().len();
    assert!(
        (90_000_000..105_000_000).contains(&length),
        "{length} bytes"
    );
    let mut fetched = 0_u64;
    let mut output = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&staged)
        .unwrap();
    let mut read = |offset, count, _| {
        original.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0; count];
        original.read_exact(&mut bytes)?;
        fetched += count as u64;
        Ok(bytes)
    };
    let end = START + SECONDS as f64;
    let mut file = crate::jellyfin::excerpt::Stage::new(length, &mut read, &mut output);
    let plan = if extension == "mkv" {
        crate::jellyfin::matroska::plan_mkv(&mut file, START, end)
    } else {
        crate::jellyfin::mp4::plan_mp4(&mut file, START, end)
    }
    .unwrap();
    let total = file.transfer(plan, || Ok(())).unwrap();
    assert_eq!(total, fetched);
    assert_eq!(output.metadata().unwrap().len(), length);
    drop(output);
    eprintln!("{demuxer} staging read {fetched} of {length} bytes");
    assert!(fetched < length / 2, "read {fetched} of {length} bytes");

    // Match the exporter's input seek and first-track mapping, then compare
    // timestamps, durations and checksums of decoded frames for both streams.
    let decode = |path: &Path| {
        let result = Command::new(&ffmpeg)
            .args(["-nostdin", "-v", "error", "-threads:v", "1", "-ss"])
            .arg(START.to_string())
            .args(["-protocol_whitelist", "file", "-f", demuxer, "-i"])
            .arg(path)
            .arg("-t")
            .arg(SECONDS.to_string())
            .args(["-map", "0:v:0", "-map", "0:a:0", "-threads:v", "1"])
            .args([
                "-c:v",
                "rawvideo",
                "-c:a",
                "pcm_s32le",
                "-f",
                "framemd5",
                "-",
            ])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let text = String::from_utf8(result.stdout).unwrap();
        let mut frames = [Vec::new(), Vec::new()];
        for line in text
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
        {
            let mut fields = line.split(',').map(str::trim);
            let track: usize = fields.next().unwrap().parse().unwrap();
            let duration: u64 = fields.nth(2).unwrap().parse().unwrap();
            frames[track].push((duration, line.to_owned()));
        }
        assert_eq!(frames[0].len(), 60);
        assert_eq!(
            frames[1].iter().map(|(n, _)| *n).sum::<u64>(),
            192_000 * SECONDS
        );
        frames
    };
    let reference = decode(&source);
    let actual = decode(&staged);
    for (track, expected) in reference.iter().enumerate() {
        assert_eq!(actual[track].len(), expected.len());
        for (index, frame) in expected.iter().enumerate() {
            assert_eq!(&actual[track][index], frame, "track {track}, frame {index}");
        }
        eprintln!("Track {track}: {} identical decoded frames", expected.len());
    }
}
