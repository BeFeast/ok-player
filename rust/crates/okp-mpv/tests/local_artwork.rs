use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::UNIX_EPOCH;

use okp_core::poster_frame::poster_cache_key;
use okp_mpv::{
    POSTER_HEIGHT, POSTER_WIDTH, decode_frame_at, decode_history_poster, history_poster_key,
};
use okp_test_fixtures::unique_temp_dir;

fn ffmpeg(root: &Path, args: &[&str]) {
    assert!(
        Command::new("ffmpeg")
            .current_dir(root)
            .args(["-v", "error", "-nostdin", "-y"])
            .args(args)
            .status()
            .expect("ffmpeg is required for artwork fixtures")
            .success()
    );
}

fn picture(root: &Path, name: &str, color: &str) {
    ffmpeg(
        root,
        &[
            "-f",
            "lavfi",
            "-i",
            &format!("color=c={color}:s=64x64"),
            "-frames:v",
            "1",
            "-threads",
            "1",
            name,
        ],
    );
}

fn poster(path: &str) -> Vec<u8> {
    let pixels = decode_history_poster(path, 0.0).expect("expected a local poster");
    assert_eq!(pixels.len(), POSTER_WIDTH * POSTER_HEIGHT * 4);
    pixels
}

fn assert_red(image: &[u8]) {
    let center = image.len() / 2 + POSTER_WIDTH * 2;
    let bgr = &image[center..center + 3];
    assert!(bgr[0] < 25 && bgr[1] < 25 && bgr[2] > 220, "{bgr:?}");
}

#[test]
fn real_audio_pictures_are_available_without_a_video_or_a_sibling_image() {
    let root = unique_temp_dir("okp-embedded");
    picture(root.path(), "art.png", "red");
    for name in ["track.mp3", "track.flac", "track.m4a"] {
        ffmpeg(
            root.path(),
            &[
                "-f",
                "lavfi",
                "-i",
                "sine=duration=0.1",
                "-i",
                "art.png",
                "-map",
                "0:a",
                "-map",
                "1:v",
                "-c:v",
                "copy",
                "-disposition:v",
                "attached_pic",
                "-metadata:s:v",
                "comment=Cover (front)",
                name,
            ],
        );
    }
    fs::remove_file(root.path().join("art.png")).unwrap();
    for name in ["track.mp3", "track.flac", "track.m4a"] {
        let file = root.path().join(name);
        let path = file.to_str().unwrap();
        assert_red(&poster(path));
        let key = history_poster_key(path).unwrap();
        assert_eq!(key.len(), 16);
        assert!(decode_frame_at(path, 0.0).is_none());
        fs::write(&file, b"no picture").unwrap();
        assert_ne!(history_poster_key(path).as_ref(), Some(&key));
        assert!(decode_history_poster(path, 60.0).is_none());
    }
}

#[test]
fn video_sidecar_overrides_the_still_without_changing_bookmark_frames() {
    let root = unique_temp_dir("okp-video-art");
    ffmpeg(
        root.path(),
        &["-f", "lavfi", "-i", "color=c=white:s=64x36:d=2", "film.y4m"],
    );
    let file = root.path().join("film.y4m");
    let path = file.to_str().unwrap();
    let info = file.metadata().unwrap();
    let time = info.modified().unwrap().duration_since(UNIX_EPOCH).unwrap();
    let original = poster_cache_key(path, info.len(), time.as_secs(), time.subsec_nanos());
    assert_eq!(history_poster_key(path).unwrap(), original);
    let still = poster(path);
    assert!(still[0] > 225);

    picture(root.path(), "film-poster.jpg", "red");
    assert_red(&poster(path));
    let red = history_poster_key(path).unwrap();
    assert_ne!(red, original);
    assert!(decode_frame_at(path, 0.5).unwrap()[0] > 225);

    fs::write(root.path().join("film-poster.jpg"), b"broken").unwrap();
    assert_ne!(history_poster_key(path).unwrap(), red);
    assert_eq!(poster(path), still);
    fs::remove_file(root.path().join("film-poster.jpg")).unwrap();
    assert_eq!(history_poster_key(path).unwrap(), original);
}

#[test]
fn audio_sidecars_are_specific_first_and_retry_after_a_broken_image() {
    let root = unique_temp_dir("okp-sidecar");
    let file = root.path().join("song.live.opus");
    fs::write(&file, b"no embedded art").unwrap();
    let path = file.to_str().unwrap();
    picture(root.path(), "other.png", "red");
    assert!(decode_history_poster(path, 0.0).is_none());
    picture(root.path(), "cover.png", "blue");
    fs::write(root.path().join("song.live.jpg"), b"broken").unwrap();
    assert!(poster(path)[POSTER_WIDTH * 2 + POSTER_WIDTH * POSTER_HEIGHT * 2] > 225);
    let key = history_poster_key(path).unwrap();
    picture(root.path(), "song.live.jpg", "red");
    assert_ne!(history_poster_key(path).unwrap(), key);
    assert_red(&poster(path));
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 4);
}
