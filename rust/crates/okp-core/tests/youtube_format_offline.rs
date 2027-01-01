use std::process::Command;

use okp_core::url_resolver::{DEFAULT_YTDL_FORMAT, youtube_vod_format};
use serde_json::{Value, json};

fn audio(id: &str, language: &str, preference: i64, note: &str) -> Value {
    json!({
        "format_id": id,
        "url": format!("http://127.0.0.1:9/{id}.m4a"),
        "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2",
        "language": language, "language_preference": preference, "format_note": note,
    })
}

#[test]
#[ignore = "requires an explicitly provided yt-dlp executable in an offline environment"]
fn youtube_format_matrix() {
    let executable = std::env::var_os("OKP_OFFLINE_YT_DLP").expect("set OKP_OFFLINE_YT_DLP");
    let temp = tempfile::tempdir().unwrap();
    let info = temp.path().join("info.json");
    let video = json!({
        "format_id": "137", "url": "http://127.0.0.1:9/video.mp4", "ext": "mp4",
        "vcodec": "avc1.640028", "acodec": "none", "width": 1920, "height": 1080,
    });
    let muxed = json!({
        "format_id": "95", "url": "http://127.0.0.1:9/video.m3u8", "protocol": "m3u8_native",
        "ext": "mp4", "vcodec": "avc1.640028", "acodec": "mp4a.40.2",
        "width": 1280, "height": 720, "language": "en",
    });
    let original = audio("140", "fr", 10, "French (Original)");
    let dub = audio("140-1", "ru", 5, "Russian (default) (dubbed)");
    let mut cases = vec![
        (
            "tagged default",
            "",
            vec![video.clone(), audio("140", "en", 5, "")],
            "137+140",
        ),
        (
            "tagged single",
            "",
            vec![video.clone(), audio("140", "en", -1, "")],
            "137+140",
        ),
        ("muxed HLS", "", vec![muxed], "95"),
        (
            "original",
            "",
            vec![video.clone(), dub.clone(), original.clone()],
            "137+140",
        ),
        (
            "chosen dub",
            "ru",
            vec![video.clone(), dub.clone(), original.clone()],
            "137+140-1",
        ),
        (
            "only dub",
            "",
            vec![video.clone(), dub.clone()],
            "137+140-1",
        ),
        (
            "clean default",
            "",
            vec![
                video.clone(),
                dub,
                audio("140-2", "de", 5, "German (default)"),
            ],
            "137+140-2",
        ),
    ];
    for (preferred, available) in [
        ("heb", "iw"),
        ("iw", "he"),
        ("id", "in"),
        ("yi", "ji"),
        ("jv", "jw"),
        ("ro", "mo"),
        ("en-US", "en"),
        ("en", "en-US"),
    ] {
        cases.push((
            available,
            preferred,
            vec![
                video.clone(),
                original.clone(),
                audio("140-2", available, -1, ""),
            ],
            "137+140-2",
        ));
    }

    let mut portrait = video.clone();
    portrait["width"] = json!(1080);
    portrait["height"] = json!(1920);
    let mut small_portrait = portrait.clone();
    small_portrait["width"] = json!(480);
    small_portrait["height"] = json!(854);
    small_portrait["format_id"] = json!("small");
    let mut large = video.clone();
    large["width"] = json!(3840);
    large["height"] = json!(2160);
    let mut unknown = large.clone();
    unknown.as_object_mut().unwrap().remove("height");
    let mut low_untagged = video.clone();
    low_untagged["format_id"] = json!("low");
    low_untagged["width"] = json!(640);
    low_untagged["height"] = json!(360);
    low_untagged["acodec"] = json!("mp4a.40.2");
    let mut large_japanese = large.clone();
    large_japanese["format_id"] = json!("japanese");
    large_japanese["language"] = json!("ja");
    large_japanese["acodec"] = json!("mp4a.40.2");
    cases.extend([
        (
            "uncapped preferred audio before untagged 360p",
            "jpn",
            vec![low_untagged, large_japanese],
            "japanese",
        ),
        (
            "portrait",
            "ru",
            vec![portrait, small_portrait, audio("140", "ru", 0, "")],
            "137+140",
        ),
        (
            "only 2160p",
            "ru",
            vec![large.clone(), original.clone(), audio("dub", "ru", -1, "")],
            "137+dub",
        ),
        (
            "unknown height",
            "ru",
            vec![unknown, original.clone(), audio("dub", "ru", -1, "")],
            "137+dub",
        ),
        (
            "uncapped last resort",
            "",
            vec![large, audio("dub", "ru", -1, "dubbed")],
            "137+dub",
        ),
    ]);
    let mut hdr = video.clone();
    hdr["format_id"] = json!("hdr");
    hdr["dynamic_range"] = json!("HDR10");
    hdr["fps"] = json!(60);
    let mut sdr = video.clone();
    sdr["fps"] = json!(60);
    let mut slow = hdr.clone();
    slow["format_id"] = json!("slow");
    slow["fps"] = json!(30);
    cases.push((
        "landscape HDR and 60 fps",
        "",
        vec![sdr, hdr, slow, original],
        "",
    ));

    let mut failed = Vec::new();
    for (name, preference, formats, expected) in cases {
        std::fs::write(
            &info,
            json!({"id": "fixture0001", "title": "Offline", "extractor": "generic",
                   "duration": 30, "formats": formats})
            .to_string(),
        )
        .unwrap();
        let select = |selector: &str| {
            Command::new(&executable)
                .args([
                    "--ignore-config",
                    "--no-cache-dir",
                    "--no-check-formats",
                    "--simulate",
                    "--proxy",
                    "http://127.0.0.1:9",
                    "--print",
                    "format_id",
                    "--load-info-json",
                ])
                .arg(&info)
                .arg("--format")
                .arg(selector)
                .output()
                .unwrap()
        };
        let baseline;
        let expected = if expected.is_empty() {
            baseline = select(DEFAULT_YTDL_FORMAT);
            assert!(baseline.status.success(), "{:?}", baseline);
            std::str::from_utf8(&baseline.stdout).unwrap().trim()
        } else {
            expected
        };
        let output = select(&youtube_vod_format(preference));
        let selected = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() || selected.trim() != expected {
            failed.push(format!(
                "{name}: expected {expected}, got {selected}{}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
