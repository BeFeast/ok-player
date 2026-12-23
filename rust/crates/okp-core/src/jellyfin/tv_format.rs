//! What Jellyfin may hand to an Apple TV 4K untouched. The server compares the
//! request with the source (`EncodingHelper.CanStreamCopyVideo` and
//! `CanStreamCopyAudio`), so the request has to name exactly what the TV plays;
//! anything else keeps the H.264 request that the server can always produce.
use serde_json::Value;

/// Far above any film on a home server, and within what the decoder takes.
const MAX_BITRATE: u64 = 160_000_000;
/// H.264 5.2 and HEVC 5.1, as Jellyfin writes them.
const MAX_LEVEL_H264: f64 = 52.0;
const MAX_LEVEL_HEVC: f64 = 153.0;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Format {
    /// The part of the query after the ids.
    pub(super) query: String,
    pub(super) copies_video: bool,
}

/// `hdr`: the TV and its screen show HDR. `safe`: a copy has failed before.
pub(super) fn choose(source: &Value, hdr: bool, safe: bool) -> Format {
    let video = first(source, "Video", |_| true);
    let Some(video) = video.filter(|video| !safe && plays(video, hdr)) else {
        return Format {
            query: "VideoCodec=h264&AudioCodec=aac&VideoBitrate=12000000&AudioBitrate=192000\
                    &MaxAudioChannels=2&MaxWidth=1920&MaxHeight=1080&SegmentContainer=ts\
                    &SegmentLength=4&MinSegments=1&BreakOnNonKeyFrames=true&RequireAvc=true\
                    &MaxVideoBitDepth=8&EnableAutoStreamCopy=true"
                .to_owned(),
            copies_video: false,
        };
    };
    // The first codec is what the server would encode to if it disagreed.
    let mut query = "VideoCodec=h264,hevc&hevc-rangetype=SDR,HDR10,HDR10Plus,HLG\
                     &MaxVideoBitDepth=10&RequireAvc=true&SegmentContainer=mp4&SegmentLength=6\
                     &MinSegments=1&BreakOnNonKeyFrames=false&EnableAutoStreamCopy=true"
        .to_owned();
    // With a limit the server refuses to copy a stream of unknown bitrate.
    if let Some(rate) = video["BitRate"].as_u64() {
        query.push_str(&format!("&VideoBitrate={rate}"));
    }
    // The server takes the first track that has channels.
    let audio = first(source, "Audio", |audio| {
        audio["Channels"].as_u64() > Some(0)
    })
    .or_else(|| first(source, "Audio", |_| true));
    let codec = audio
        .and_then(|audio| audio["Codec"].as_str())
        .unwrap_or("");
    let channels = audio.and_then(|audio| audio["Channels"].as_u64());
    query.push_str(&match codec.to_ascii_lowercase().as_str() {
        // An audio limit would turn a 640 kbit/s AC-3 track into AAC.
        codec @ ("aac" | "ac3" | "eac3") if channels.is_some_and(|n| (1..=8).contains(&n)) => {
            format!("&AudioCodec={codec}&MaxAudioChannels=8")
        }
        _ => "&AudioCodec=aac&AudioBitrate=192000&MaxAudioChannels=2".to_owned(),
    });
    Format {
        query,
        copies_video: true,
    }
}

/// The server orders by index too.
fn first<'a>(source: &'a Value, kind: &str, fits: impl Fn(&Value) -> bool) -> Option<&'a Value> {
    source["MediaStreams"]
        .as_array()?
        .iter()
        .filter(|stream| stream["Type"] == kind && fits(stream))
        .min_by_key(|stream| stream["Index"].as_i64())
}

fn plays(video: &Value, hdr: bool) -> bool {
    let text = |key: &str| video[key].as_str().unwrap_or("");
    let within = |key: &str, most: u64| video[key].as_u64().is_some_and(|n| n > 0 && n <= most);
    let level = |most: f64| video["Level"].as_f64().is_none_or(|level| level <= most);
    if video["IsInterlaced"] == true
        || video["IsAnamorphic"] == true
        || !within("Width", 4096)
        || !within("Height", 2304)
        || video["BitRate"]
            .as_u64()
            .is_some_and(|rate| rate > MAX_BITRATE)
    {
        return false;
    }
    let range = text("VideoRangeType");
    match text("Codec").to_ascii_lowercase().as_str() {
        "h264" => {
            matches!(
                text("Profile"),
                "Baseline" | "Constrained Baseline" | "Main" | "High"
            ) && matches!(text("PixelFormat"), "" | "yuv420p" | "yuvj420p")
                && video["BitDepth"].as_u64().is_none_or(|bits| bits == 8)
                && video["IsAVC"] != false
                && range == "SDR"
                && level(MAX_LEVEL_H264)
        }
        "hevc" => {
            matches!(text("Profile"), "Main" | "Main 10")
                && matches!(text("PixelFormat"), "" | "yuv420p" | "yuv420p10le")
                && video["BitDepth"].as_u64().is_none_or(|bits| bits <= 10)
                && level(MAX_LEVEL_HEVC)
                && match range {
                    "SDR" => true,
                    // Dolby Vision 7 and 8 carry a base layer that is HDR10 or HLG by
                    // itself. Without DOVI in the request the server labels it as that.
                    "HDR10"
                    | "HDR10Plus"
                    | "HLG"
                    | "DOVIWithHDR10"
                    | "DOVIWithHDR10Plus"
                    | "DOVIWithHLG"
                    | "DOVIWithEL"
                    | "DOVIWithELHDR10Plus" => hdr,
                    // Profile 5 has no such layer.
                    _ => false,
                }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hevc(range: &str) -> Value {
        json!({"Type":"Video","Index":0,"Codec":"hevc","Profile":"Main 10","PixelFormat":"yuv420p10le",
            "BitDepth":10,"Level":153.0,"Width":3840,"Height":2160,"BitRate":61_000_000,"VideoRangeType":range})
    }

    fn h264() -> Value {
        json!({"Type":"Video","Index":0,"Codec":"h264","Profile":"High","PixelFormat":"yuv420p","IsAVC":true,
            "BitDepth":8,"Level":41,"Width":1920,"Height":1080,"BitRate":24_000_000,"VideoRangeType":"SDR"})
    }

    fn audio(codec: &str, channels: u32) -> Value {
        json!({"Type":"Audio","Index":1,"Codec":codec,"Channels":channels,"BitRate":640_000})
    }

    fn with(mut video: Value, changes: Value) -> Value {
        for (key, value) in changes.as_object().unwrap() {
            video[key] = value.clone();
        }
        video
    }

    fn ask(video: Value, audio: Value, hdr: bool) -> Format {
        choose(&json!({"MediaStreams":[audio,video]}), hdr, false)
    }

    #[test]
    fn films_the_tv_decodes_are_copied_into_fmp4() {
        let base_layers = [
            "SDR",
            "HDR10",
            "HDR10Plus",
            "HLG",
            "DOVIWithHDR10",
            "DOVIWithHDR10Plus",
            "DOVIWithHLG",
            "DOVIWithEL",
            "DOVIWithELHDR10Plus",
        ];
        for video in base_layers.map(hevc).into_iter().chain([
            h264(),
            with(
                hevc("SDR"),
                json!({"Profile":"Main","PixelFormat":"yuv420p","BitDepth":8}),
            ),
        ]) {
            let format = ask(video.clone(), audio("eac3", 6), true);
            assert!(format.copies_video, "{video}");
            for part in [
                "SegmentContainer=mp4",
                "VideoCodec=h264,hevc",
                "MaxVideoBitDepth=10",
            ] {
                assert!(format.query.contains(part), "{}", format.query);
            }
            // Nothing below the film's own size and rate, which would force an encode.
            assert!(
                format
                    .query
                    .contains(&format!("VideoBitrate={}", video["BitRate"]))
            );
            assert!(!format.query.contains("MaxWidth") && !format.query.contains("DOVI"));
        }
        // A limit makes the server refuse a stream whose rate it does not know.
        let unknown = ask(with(h264(), json!({"BitRate":null})), audio("aac", 2), true);
        assert!(unknown.copies_video && !unknown.query.contains("VideoBitrate"));
    }

    #[test]
    fn everything_else_keeps_the_h264_request() {
        let today = "VideoCodec=h264&AudioCodec=aac&VideoBitrate=12000000&AudioBitrate=192000\
            &MaxAudioChannels=2&MaxWidth=1920&MaxHeight=1080&SegmentContainer=ts&SegmentLength=4\
            &MinSegments=1&BreakOnNonKeyFrames=true&RequireAvc=true&MaxVideoBitDepth=8\
            &EnableAutoStreamCopy=true";
        for video in [
            with(
                h264(),
                json!({"Profile":"High 10","PixelFormat":"yuv420p10le","BitDepth":10}),
            ),
            with(h264(), json!({"IsInterlaced":true})),
            with(h264(), json!({"IsAVC":false})),
            with(h264(), json!({"BitRate":200_000_000})),
            with(
                hevc("HDR10"),
                json!({"Profile":"Rext","PixelFormat":"yuv422p10le"}),
            ),
            with(hevc("HDR10"), json!({"Width":7680,"Height":4320})),
            with(hevc("HDR10"), json!({"Level":183})),
            hevc("DOVI"),
            hevc("DOVIInvalid"),
            hevc("DOVIWithSDR"),
            hevc("Unknown"),
            with(h264(), json!({"Codec":"av1","Profile":"Main"})),
            with(h264(), json!({"Codec":"vc1","Profile":"Advanced"})),
            with(
                h264(),
                json!({"Codec":"mpeg4","Profile":"Advanced Simple Profile"}),
            ),
        ] {
            let format = ask(video.clone(), audio("ac3", 6), true);
            assert_eq!(
                (format.query.as_str(), format.copies_video),
                (today, false),
                "{video}"
            );
        }
        assert_eq!(choose(&json!({}), true, false).query, today);
        // An SDR screen gets the server's tone mapping, and a copy that failed is not repeated.
        assert_eq!(ask(hevc("HDR10"), audio("aac", 2), false).query, today);
        assert!(ask(hevc("SDR"), audio("aac", 2), false).copies_video);
        let failed = choose(&json!({"MediaStreams":[h264()]}), true, true);
        assert_eq!(failed.query, today);
    }

    #[test]
    fn dolby_digital_and_aac_are_copied_and_other_audio_becomes_stereo_aac() {
        for codec in ["aac", "ac3", "eac3"] {
            let query = ask(hevc("HDR10"), audio(codec, 6), true).query;
            assert!(query.contains(&format!("AudioCodec={codec}&MaxAudioChannels=8")));
            assert!(
                !query.contains("AudioBitrate"),
                "640 kbit/s is not too much"
            );
        }
        for codec in ["flac", "dts", "truehd", "opus", "pcm_s24le"] {
            let query = ask(hevc("HDR10"), audio(codec, 6), true).query;
            assert!(query.ends_with("&AudioCodec=aac&AudioBitrate=192000&MaxAudioChannels=2"));
        }
        // The server takes the first track by index that has channels.
        let two = json!({"MediaStreams":[h264(), {"Type":"Audio","Index":4,"Codec":"aac","Channels":2},
            {"Type":"Audio","Index":2,"Codec":"dts","Channels":6}]});
        assert!(
            choose(&two, true, false)
                .query
                .contains("AudioCodec=aac&AudioBitrate")
        );
    }
}
