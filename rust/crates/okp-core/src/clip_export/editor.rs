//! Clip color conversion and editing. Only validated numbers and fixed filter names enter the graph.

use std::io::Read;

use super::*;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipFrameSteps {
    pub fps: f64,
    pub previous_start: Option<String>,
    pub next_start: Option<String>,
    pub previous_end: Option<String>,
    pub next_end: Option<String>,
}

impl ClipFrameSteps {
    /// Use the same nominal frame grid as the transport. A missing rate cannot be guessed.
    pub fn project(
        start: Option<f64>,
        end: Option<f64>,
        duration: Option<f64>,
        fps: Option<f64>,
    ) -> Option<Self> {
        let fps = fps.filter(|v| v.is_finite() && (0.01..=1000.0).contains(v))?;
        let duration = duration.filter(|v| v.is_finite() && *v > 0.0)?;
        let step = |seconds: Option<f64>, forward| {
            let seconds =
                seconds.filter(|v| (0.0..=duration).contains(v) && v * fps < i64::MAX as f64)?;
            let target =
                crate::seek_readout::frame_step_target(seconds, Some(fps), forward, duration);
            (format_editable_time(target) != format_editable_time(seconds))
                .then(|| format_editable_time(target))
        };
        Some(Self {
            fps,
            previous_start: step(start, false),
            next_start: step(start, true),
            previous_end: step(end, false),
            next_end: step(end, true),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipLook {
    Neutral,
    Warm,
    Cool,
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipEdits {
    pub look: ClipLook,
    pub cube_path: Option<PathBuf>,
    /// None keeps the full frame. 0–100 positions the 9:16 crop along the longer axis.
    pub portrait_position: Option<u8>,
    /// Explicitly assume limited-range Rec.709 for untagged 8-bit YUV only.
    #[serde(default)]
    pub assume_untagged: bool,
}

impl ClipEdits {
    /// Converting HDR to SDR still needs a filter graph when the look is Off.
    pub const NEUTRAL: Self = Self {
        look: ClipLook::Neutral,
        cube_path: None,
        portrait_position: None,
        assume_untagged: false,
    };

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.portrait_position.is_some_and(|v| v > 100) {
            return Err("Crop position must be between 0 and 100.");
        }
        match (self.look, &self.cube_path) {
            (ClipLook::Custom, Some(path))
                if path.is_absolute()
                    && path
                        .extension()
                        .is_some_and(|v| v.eq_ignore_ascii_case("cube")) =>
            {
                Ok(())
            }
            (ClipLook::Custom, _) => Err("Choose a local 3D .cube LUT."),
            (_, Some(_)) => Err("A LUT file is only valid with the custom look."),
            (_, None) => Ok(()),
        }
    }
}

/// FFprobe examines the same video stream FFmpeg maps, independently of player track selection.
pub fn build_color_probe_args(source: &Path) -> Vec<String> {
    let mut args = [
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        concat!(
            "stream=codec_name,codec_tag_string,pix_fmt,color_space,color_transfer,",
            "color_primaries,color_range,sample_aspect_ratio:",
            "stream_side_data=side_data_type,dv_profile,dv_bl_signal_compatibility_id,",
            "bl_present_flag,el_present_flag,rotation"
        ),
        "-of",
        "json",
        "-i",
    ]
    .map(str::to_owned)
    .to_vec();
    args.push(source.to_string_lossy().into_owned());
    args
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipInputColor {
    Limited709,
    Full709,
    LimitedHlg2020,
    LimitedPq2020,
}

impl ClipInputColor {
    pub fn is_hdr(self) -> bool {
        matches!(self, Self::LimitedHlg2020 | Self::LimitedPq2020)
    }
}

/// None means the ordinary unfiltered MP4 path (including audio-only files).
/// Inspect HDR metadata even with the look turned off: an 8-bit encode needs tone mapping.
pub fn inspect_clip_input(
    report: &str,
    edits: Option<&ClipEdits>,
) -> Result<Option<ClipInputColor>, &'static str> {
    const INVALID: &str = "Could not verify the source color tags.";
    let report: serde_json::Value = serde_json::from_str(report).map_err(|_| INVALID)?;
    let streams = report["streams"].as_array().ok_or(INVALID)?;
    let Some(stream) = streams.first() else {
        return if edits.is_none() {
            Ok(None)
        } else {
            Err("Editing requires a video stream.")
        };
    };
    if !stream.is_object() {
        return Err(INVALID);
    }
    let tag = |key: &str| stream[key].as_str().unwrap_or("unknown");
    let transfer = tag("color_transfer");
    let mut dovi = false;
    if let Some(items) = stream.get("side_data_list") {
        for item in items.as_array().ok_or(INVALID)? {
            let name = item["side_data_type"]
                .as_str()
                .ok_or(INVALID)?
                .to_ascii_lowercase();
            if name.contains("dovi") || name.contains("dolby vision") {
                // Treat only a confirmed standalone base layer as regular HDR.
                // Profile 5 is not PQ YUV, even if its container claims otherwise.
                if dovi
                    || item["dv_profile"] != 8
                    || item["bl_present_flag"] != 1
                    || item["el_present_flag"] != 0
                    || !matches!(
                        (item["dv_bl_signal_compatibility_id"].as_u64(), transfer),
                        (Some(1), "smpte2084") | (Some(4), "arib-std-b67")
                    )
                {
                    return Err(
                        "Dolby Vision export requires a verified HDR10 (8.1) or HLG (8.4) base layer.",
                    );
                }
                dovi = true;
            } else if transfer == "smpte2084"
                && matches!(
                    name.as_str(),
                    "mastering display metadata" | "content light level metadata"
                )
            {
                // Static HDR10 metadata can inform tone mapping, never the SDR output.
                continue;
            } else if ["mastering display", "content light", "hdr"]
                .iter()
                .any(|key| name.contains(key))
            {
                return Err("Unsupported HDR metadata for SDR conversion.");
            }
        }
    }
    if !dovi && matches!(tag("codec_tag_string"), "dvhe" | "dvh1" | "dva1" | "dvav") {
        return Err(
            "Cannot verify the Dolby Vision profile. An HDR10 or HLG base layer is required.",
        );
    }
    let square = matches!(tag("sample_aspect_ratio"), "unknown" | "N/A" | "1:1");
    if matches!(transfer, "arib-std-b67" | "smpte2084") {
        if tag("codec_name") != "hevc"
            || tag("pix_fmt") != "yuv420p10le"
            || tag("color_range") != "tv"
            || tag("color_space") != "bt2020nc"
            || tag("color_primaries") != "bt2020"
        {
            return Err(
                "HDR conversion requires limited-range 10-bit HEVC with BT.2020, BT.2020nc and PQ or HLG tags.",
            );
        }
        if !square {
            return Err("HDR conversion requires square pixels.");
        }
        return Ok(Some(if transfer == "smpte2084" {
            ClipInputColor::LimitedPq2020
        } else {
            ClipInputColor::LimitedHlg2020
        }));
    }
    if tag("color_primaries") == "bt2020" || matches!(tag("color_space"), "bt2020nc" | "bt2020c") {
        return Err("BT.2020 video requires verified PQ or HLG tags for SDR conversion.");
    }
    let Some(edits) = edits else {
        return Ok(None);
    };
    if !square {
        return Err("Editing requires square pixels.");
    }
    let can_assume =
        edits.assume_untagged && matches!(tag("pix_fmt"), "yuv420p" | "yuv422p" | "yuv444p");
    let tags = [
        tag("color_space"),
        tag("color_transfer"),
        tag("color_primaries"),
    ];
    if tags.iter().any(|&v| !matches!(v, "bt709" | "unknown")) {
        return Err("These color tags are incompatible with SDR Rec.709 editing.");
    }
    if !can_assume && (tags.contains(&"unknown") || tag("color_range") == "unknown") {
        return Err("Incomplete color tags. Only known 8-bit SDR YUV can use Assume Rec.709.");
    }
    match tag("color_range") {
        "tv" => Ok(Some(ClipInputColor::Limited709)),
        "pc" => Ok(Some(ClipInputColor::Full709)),
        "unknown" if can_assume => Ok(Some(ClipInputColor::Limited709)),
        _ => Err("Cannot determine the source color range."),
    }
}

const MAX_CUBE_BYTES: u64 = 16 * 1024 * 1024;
const INVALID_CUBE: &str =
    "Choose a complete 3D .cube LUT (size 2–65, standard 0–1 domain, up to 16 MB).";

/// Snapshot only validated numeric rows in a private directory. FFmpeg sees a constant
/// relative filename even when the picked path contains filter syntax or quotes.
pub fn stage_cube(path: &Path) -> Result<tempfile::TempDir, &'static str> {
    let meta = fs::metadata(path).map_err(|_| "Could not read the selected LUT.")?;
    if !meta.is_file() || meta.len() > MAX_CUBE_BYTES {
        return Err(INVALID_CUBE);
    }
    let mut contents = String::new();
    fs::File::open(path)
        .map_err(|_| "Could not open the selected LUT.")?
        .take(MAX_CUBE_BYTES + 1)
        .read_to_string(&mut contents)
        .map_err(|_| INVALID_CUBE)?;
    if contents.len() as u64 > MAX_CUBE_BYTES {
        return Err(INVALID_CUBE);
    }
    let mut canonical = String::new();
    let mut expected = None;
    let mut rows = 0;
    for raw in contents.trim_start_matches('\u{feff}').lines() {
        let line = raw.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split_ascii_whitespace();
        let first = fields.next().ok_or(INVALID_CUBE)?;
        if first == "TITLE" && rows == 0 {
            continue;
        }
        if first == "LUT_3D_SIZE" && expected.is_none() {
            let n = fields
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|n| (2..=65).contains(n))
                .ok_or(INVALID_CUBE)?;
            if fields.next().is_some() {
                return Err(INVALID_CUBE);
            }
            expected = Some(n.pow(3));
            canonical.push_str(&format!("LUT_3D_SIZE {n}\n"));
            continue;
        }
        let number = |value: Option<&str>| {
            value
                .and_then(|s| s.parse::<f32>().ok())
                .filter(|n| n.is_finite() && n.abs() <= 64.0)
                .ok_or(INVALID_CUBE)
        };
        if matches!(first, "DOMAIN_MIN" | "DOMAIN_MAX") && rows == 0 {
            let domain = if first == "DOMAIN_MIN" { 0.0 } else { 1.0 };
            for _ in 0..3 {
                if number(fields.next())? != domain {
                    return Err(INVALID_CUBE);
                }
            }
            if fields.next().is_some() {
                return Err(INVALID_CUBE);
            }
            continue;
        }
        if rows >= expected.ok_or(INVALID_CUBE)? {
            return Err(INVALID_CUBE);
        }
        let (r, g, b) = (
            number(Some(first))?,
            number(fields.next())?,
            number(fields.next())?,
        );
        if fields.next().is_some() {
            return Err(INVALID_CUBE);
        }
        canonical.push_str(&format!("{r} {g} {b}\n"));
        rows += 1;
    }
    if expected != Some(rows) {
        return Err(INVALID_CUBE);
    }
    let mut builder = tempfile::Builder::new();
    builder.prefix("clip-lut-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = builder
        .tempdir()
        .map_err(|_| "Cannot prepare a private LUT folder.")?;
    fs::write(directory.path().join("look.cube"), canonical)
        .map_err(|_| "Cannot prepare the selected LUT.")?;
    Ok(directory)
}

// Map HLG at a nominal 1000-nit peak. For PQ, let tonemap use the frame's
// MaxCLL or mastering peak. Remove the source HDR side data before encoding.
fn hdr_to_rgb(transfer: &str, peak: &str) -> String {
    format!(
        "zscale=matrixin=bt2020nc:primariesin=bt2020:transferin={transfer}:\
         rangein=limited:transfer=linear:npl=100,format=gbrpf32le,\
         zscale=primaries=bt709,tonemap=tonemap=hable:desat=0{peak},\
         zscale=transfer=bt709:range=full,format=gbrp16le,sidedata=mode=delete"
    )
}

const SDR_OUTPUT: &str = concat!(
    "scale=in_range=full:out_range=tv:out_color_matrix=bt709,format=yuv420p,",
    "setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709"
);

fn edit_rgb(edits: &ClipEdits) -> String {
    let mut filters = Vec::new();
    if let Some(position) = edits.portrait_position {
        // Use the largest exact 9:16 rectangle with even dimensions, after autorotation.
        let unit = r"floor(min(iw/18\,ih/32))";
        filters.push(format!(
            r"crop=w=18*{unit}:h=32*{unit}:x=round((iw-ow)*if(gte(a\,9/16)\,{position}/100\,0.5)):y=round((ih-oh)*if(lt(a\,9/16)\,{position}/100\,0.5))"
        ));
    }
    match edits.look {
        ClipLook::Neutral => {}
        ClipLook::Warm => filters.push("colorchannelmixer=rr=1.05:gg=0.96:bb=0.80".into()),
        ClipLook::Cool => filters.push("colorchannelmixer=rr=0.83:gg=0.98:bb=1.05".into()),
        ClipLook::Custom => filters.push("lut3d=file=look.cube:interp=tetrahedral".into()),
    }
    filters.push(SDR_OUTPUT.into());
    filters.join(",")
}

fn input_rgb(input: ClipInputColor) -> String {
    match input {
        ClipInputColor::Limited709 => {
            "scale=in_color_matrix=bt709:in_range=tv:out_range=full,format=gbrp16le".into()
        }
        ClipInputColor::Full709 => {
            "scale=in_color_matrix=bt709:in_range=full:out_range=full,format=gbrp16le".into()
        }
        ClipInputColor::LimitedHlg2020 => hdr_to_rgb("arib-std-b67", ":peak=10"),
        ClipInputColor::LimitedPq2020 => hdr_to_rgb("smpte2084", ""),
    }
}

fn video_filter(edits: &ClipEdits, input: ClipInputColor) -> String {
    format!("{},{}", input_rgb(input), edit_rgb(edits))
}

pub fn build_edited_args(
    source: &Path,
    selection: ClipExportSelection,
    audio: ClipExportAudio,
    staged_output: &Path,
    edits: &ClipEdits,
    input: ClipInputColor,
) -> Vec<String> {
    encode_args(
        source,
        selection,
        ClipExportFormat::VideoClip,
        audio,
        staged_output,
        Some(video_filter(edits, input)),
    )
}

/// One decode of frame A. The right side runs the exact export filter chain before display scaling.
pub fn build_comparison_args(
    source: &Path,
    start: f64,
    staged_output: &Path,
    edits: &ClipEdits,
    input: ClipInputColor,
) -> Vec<String> {
    let display = |range: &str| {
        format!(
            "scale=w=384:h=216:force_original_aspect_ratio=decrease:in_color_matrix=bt709:in_range={range}:out_range=full,format=rgb24,setsar=1,pad=384:216:(ow-iw)/2:(oh-ih)/2"
        )
    };
    // Convert HDR once before the split. Both halves are SDR, only the right has edits.
    let (prefix, before, after) = match input {
        ClipInputColor::LimitedHlg2020 | ClipInputColor::LimitedPq2020 => (
            format!("{},", input_rgb(input)),
            format!("{SDR_OUTPUT},{}", display("tv")),
            edit_rgb(edits),
        ),
        ClipInputColor::Limited709 | ClipInputColor::Full709 => (
            String::new(),
            display(if input == ClipInputColor::Full709 {
                "full"
            } else {
                "tv"
            }),
            video_filter(edits, input),
        ),
    };
    let graph = format!(
        "{prefix}split[before][edit];[before]{before}[left];[edit]{after},{}[right];[left][right]hstack",
        display("tv")
    );
    let mut args = [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-filter_threads",
        "1",
        "-ss",
    ]
    .map(str::to_owned)
    .to_vec();
    args.extend([
        ffmpeg_time(start),
        "-i".into(),
        source.to_string_lossy().into_owned(),
    ]);
    args.extend(["-map", "0:v:0", "-an", "-vf"].map(str::to_owned));
    args.push(graph);
    args.extend(
        [
            "-frames:v",
            "1",
            "-c:v",
            "png",
            "-threads:v",
            "1",
            "-f",
            "image2",
            "-update",
            "1",
        ]
        .map(str::to_owned),
    );
    args.push(staged_output.to_string_lossy().into_owned());
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_export_all_one_second_frame_ranges_meet_the_minimum() {
        let source = ClipExportSourceEligibility::Eligible {
            duration_seconds: 30.0,
        };
        for first in 0..=240 {
            let a = format_editable_time(f64::from(first) / 24.0);
            let b = format_editable_time(f64::from(first + 24) / 24.0);
            let (_, _, validation) =
                evaluate_range_text(source, &a, &b, ClipExportLimits::default());
            assert!(validation.is_ready(), "{a} to {b}");
        }
        let (_, _, short) =
            evaluate_range_text(source, "00:01.000001", "00:02", ClipExportLimits::default());
        assert!(!short.is_ready());
    }

    #[test]
    fn clip_export_steps_round_trip_fractional_rates_and_clamp_each_edge() {
        let rate = 24_000.0 / 1_001.0;
        let mut time = Some(0.0);
        for frame in 1..=240 {
            let steps = ClipFrameSteps::project(time, Some(20.0), Some(20.0), Some(rate)).unwrap();
            if frame == 1 {
                assert_eq!(steps.previous_start, None);
                assert_eq!(steps.next_end, None);
            }
            time = time_code::parse(steps.next_start.as_deref());
            assert!((time.unwrap() - f64::from(frame) / rate).abs() <= 0.000_000_51);
        }
        assert_eq!(format_editable_time(59.9999997), "01:00");
        assert_eq!(format_editable_time(3610.041667), "01:00:10.041667");
        assert!(ClipFrameSteps::project(time, None, Some(20.0), None).is_none());
        let args = build_encode_args_with_audio(
            Path::new("source.mov"),
            ClipExportSelection {
                start_seconds: 1.041667,
                end_seconds: 2.083333,
            },
            ClipExportFormat::VideoClip,
            ClipExportAudio::Original,
            Path::new("target.mp4"),
        );
        assert!(args.windows(2).any(|w| w == ["-ss", "1.041667"]));
        assert!(args.windows(2).any(|w| w == ["-t", "1.041666"]));
        assert!(!args.iter().any(|s| s == "-vf"));
    }

    #[test]
    fn clip_export_never_assumes_sdr_for_hdr_or_conflicting_tags() {
        let inspect = |report: &str, assume_untagged| {
            inspect_clip_input(
                report,
                Some(&ClipEdits {
                    assume_untagged,
                    ..ClipEdits::NEUTRAL
                }),
            )
        };
        let untagged = r#"{"streams":[{"pix_fmt":"yuv420p"}]}"#;
        assert_eq!(inspect_clip_input(untagged, None), Ok(None));
        assert_eq!(inspect_clip_input(r#"{"streams":[]}"#, None), Ok(None));
        assert!(inspect(untagged, false).is_err());
        assert_eq!(
            inspect(untagged, true),
            Ok(Some(ClipInputColor::Limited709))
        );
        assert!(inspect(&untagged.replace("yuv420p", "yuv420p10le"), true).is_err());
        let sdr = r#"{"streams":[{"color_space":"bt709","color_transfer":"bt709","color_primaries":"bt709","color_range":"pc","pix_fmt":"yuv420p"}]}"#;
        assert_eq!(inspect(sdr, false), Ok(Some(ClipInputColor::Full709)));
        assert_eq!(inspect_clip_input(sdr, None), Ok(None));
        let partial = sdr.replace("\"color_transfer\":\"bt709\",", "");
        assert!(inspect(&partial, false).unwrap_err().contains("Incomplete"));
        assert_eq!(inspect(&partial, true), Ok(Some(ClipInputColor::Full709)));
        for (field, value) in [
            ("color_transfer", "smpte2084"),
            ("color_transfer", "arib-std-b67"),
            ("color_primaries", "bt2020"),
            ("color_space", "bt2020nc"),
            ("sample_aspect_ratio", "8:9"),
        ] {
            let mut json: serde_json::Value = serde_json::from_str(sdr).unwrap();
            json["streams"][0][field] = value.into();
            assert!(inspect(&json.to_string(), true).is_err());
        }
        let mut json: serde_json::Value = serde_json::from_str(sdr).unwrap();
        json["streams"][0]["side_data_list"] =
            serde_json::json!([{"side_data_type": "DOVI configuration record"}]);
        assert!(inspect(&json.to_string(), true).is_err());
    }

    #[test]
    fn clip_export_tone_maps_verified_hlg_or_dolby_vision_8_4() {
        let phone = serde_json::json!({"streams":[{
            "codec_name":"hevc", "codec_tag_string":"hvc1", "pix_fmt":"yuv420p10le",
            "color_range":"tv", "color_space":"bt2020nc", "color_transfer":"arib-std-b67",
            "color_primaries":"bt2020", "sample_aspect_ratio":"1:1",
            "side_data_list":[
                {"side_data_type":"DOVI configuration record", "dv_profile":8,
                 "dv_bl_signal_compatibility_id":4,"bl_present_flag":1,"el_present_flag":0},
                {"side_data_type":"Ambient viewing environment"},
                {"side_data_type":"Display Matrix","rotation":90}
            ]
        }]});
        let edit = ClipEdits {
            look: ClipLook::Warm,
            assume_untagged: true,
            ..ClipEdits::NEUTRAL
        };
        for edits in [None, Some(&edit)] {
            let inspect =
                |report: &serde_json::Value| inspect_clip_input(&report.to_string(), edits);
            let expected = Ok(Some(ClipInputColor::LimitedHlg2020));
            assert_eq!(inspect(&phone), expected);
            for (field, value) in [
                ("dv_profile", 5),
                ("dv_bl_signal_compatibility_id", 1),
                ("bl_present_flag", 0),
                ("el_present_flag", 1),
            ] {
                let mut bad = phone.clone();
                bad["streams"][0]["side_data_list"][0][field] = value.into();
                assert!(inspect(&bad).unwrap_err().contains("Dolby Vision"));
                bad["streams"][0]["side_data_list"][0][field] = serde_json::Value::Null;
                assert!(inspect(&bad).is_err());
            }
            for (field, value) in [
                ("codec_name", "h264"),
                ("pix_fmt", "yuv420p"),
                ("color_space", "bt2020c"),
                ("color_transfer", "smpte2084"),
                ("color_primaries", "bt709"),
                ("color_range", "pc"),
                ("sample_aspect_ratio", "8:9"),
            ] {
                let mut bad = phone.clone();
                bad["streams"][0][field] = value.into();
                assert!(inspect(&bad).is_err(), "{field}");
            }
            let mut plain = phone.clone();
            plain["streams"][0]
                .as_object_mut()
                .unwrap()
                .remove("side_data_list");
            assert_eq!(inspect(&plain), expected);
            plain["streams"][0]["codec_tag_string"] = "dvh1".into();
            assert!(inspect(&plain).is_err());
            plain["streams"][0]["codec_tag_string"] = "hvc1".into();
            plain["streams"][0]["color_transfer"] = "unknown".into();
            assert!(inspect(&plain).is_err());
        }
    }

    #[test]
    fn clip_export_verifies_dolby_vision_8_1_and_pq_even_when_look_is_off() {
        let movie = serde_json::json!({"streams":[{
            "codec_name":"hevc", "codec_tag_string":"[0][0][0][0]", "pix_fmt":"yuv420p10le",
            "color_range":"tv", "color_space":"bt2020nc", "color_transfer":"smpte2084",
            "color_primaries":"bt2020", "sample_aspect_ratio":"1:1",
            "side_data_list":[
                {"side_data_type":"DOVI configuration record", "dv_profile":8,
                 "dv_bl_signal_compatibility_id":1, "bl_present_flag":1, "el_present_flag":0},
                {"side_data_type":"Mastering display metadata"},
                {"side_data_type":"Content light level metadata"}
            ]
        }]});
        let edits = ClipEdits {
            assume_untagged: true,
            ..ClipEdits::NEUTRAL
        };
        for edit in [None, Some(&edits)] {
            let inspect =
                |report: &serde_json::Value| inspect_clip_input(&report.to_string(), edit);
            let expected = Ok(Some(ClipInputColor::LimitedPq2020));
            assert_eq!(inspect(&movie), expected);
            let mut hdr10 = movie.clone();
            hdr10["streams"][0]["side_data_list"]
                .as_array_mut()
                .unwrap()
                .remove(0);
            assert_eq!(inspect(&hdr10), expected);
            hdr10["streams"][0]["side_data_list"] = serde_json::json!([]);
            assert_eq!(inspect(&hdr10), expected);
            hdr10["streams"][0]["codec_tag_string"] = "dvhe".into();
            assert!(inspect(&hdr10).is_err());
            for (key, value) in [
                ("dv_profile", 5),
                ("dv_bl_signal_compatibility_id", 4),
                ("bl_present_flag", 0),
                ("el_present_flag", 1),
            ] {
                let mut bad = movie.clone();
                bad["streams"][0]["side_data_list"][0][key] = value.into();
                assert!(inspect(&bad).unwrap_err().contains("Dolby Vision"));
            }
            let mut duplicate = movie.clone();
            duplicate["streams"][0]["side_data_list"][1] =
                movie["streams"][0]["side_data_list"][0].clone();
            assert!(inspect(&duplicate).is_err());
            for (key, value) in [
                ("codec_name", "h264"),
                ("pix_fmt", "yuv420p"),
                ("color_space", "bt2020c"),
                ("color_transfer", "arib-std-b67"),
                ("color_primaries", "bt709"),
                ("color_range", "pc"),
                ("sample_aspect_ratio", "8:9"),
            ] {
                let mut bad = movie.clone();
                bad["streams"][0][key] = value.into();
                assert!(inspect(&bad).is_err(), "{key}");
            }
        }
    }

    #[test]
    fn clip_export_only_stages_complete_numeric_luts_and_keeps_paths_out_of_filters() {
        let parent = tempfile::tempdir().unwrap();
        let picked = parent.path().join("Odd ' [],;hflip.cube");
        let valid = "TITLE \"look\"\nLUT_3D_SIZE 2\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        for invalid in [
            valid.replace("1 0 1\n", ""),
            valid.replace("1 1 0", "NaN 1 0"),
            valid.replace("SIZE 2", "SIZE 65535"),
            valid.replace("MIN 0", "MIN -1"),
            format!("{valid}1 2 3\n"),
        ] {
            fs::write(&picked, invalid).unwrap();
            assert!(stage_cube(&picked).is_err());
        }
        fs::write(&picked, valid).unwrap();
        let temp = stage_cube(&picked).unwrap();
        let copy = temp.path().join("look.cube");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(temp.path()).unwrap().permissions().mode() & 0o077,
                0
            );
        }
        assert_eq!(fs::read_to_string(&copy).unwrap().lines().count(), 9);
        drop(temp);
        assert!(!copy.exists());
        assert_eq!(fs::read_to_string(&picked).unwrap(), valid);
        let mut edits = ClipEdits {
            look: ClipLook::Custom,
            cube_path: Some(picked),
            portrait_position: Some(101),
            assume_untagged: false,
        };
        assert!(edits.validate().is_err());
        edits.portrait_position = Some(0);
        edits.validate().unwrap();
        let filter = video_filter(&edits, ClipInputColor::Limited709);
        assert!(!filter.contains("hflip"));
        let export = build_edited_args(
            Path::new("source.mov"),
            ClipExportSelection {
                start_seconds: 0.0,
                end_seconds: 1.5,
            },
            ClipExportAudio::Original,
            Path::new("output.mp4"),
            &edits,
            ClipInputColor::Limited709,
        );
        let preview = build_comparison_args(
            Path::new("source.mov"),
            0.0,
            Path::new("output.png"),
            &edits,
            ClipInputColor::Limited709,
        );
        for args in [export, preview] {
            assert_eq!(args.iter().filter(|s| *s == "-vf").count(), 1);
            assert!(
                args.windows(2)
                    .any(|pair| pair[0] == "-vf" && pair[1].contains(&filter))
            );
        }
    }
}
