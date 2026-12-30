//! What Jellyfin may hand to a TV untouched. The server compares the
//! request with the source (`EncodingHelper.CanStreamCopyVideo` and
//! `CanStreamCopyAudio`), so the request has to name exactly what the TV plays;
//! anything else keeps the H.264 request that the server can always produce.
use serde::Deserialize;
use serde_json::Value;

/// What a TV and its screen play. What is missing does not play.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Tv {
    h264: Option<Decoder>,
    hevc: Option<Decoder>,
    /// Main 10. Not every decoder has it.
    hevc10: Option<Decoder>,
    /// The most channels, decoded or passed on to what is connected.
    aac: u64,
    ac3: u64,
    eac3: u64,
    /// What the screen shows.
    hdr10: bool,
    hlg: bool,
    /// Copies come in fragmented MP4, the only way AVPlayer takes HEVC. ffmpeg gives its
    /// first segment a time below zero, which Media3 refuses, so others get MPEG-TS.
    #[serde(skip)]
    fmp4: bool,
    /// The most pictures in a second, whatever their size.
    #[serde(skip)]
    fps: Option<f64>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
struct Decoder {
    /// As Jellyfin writes it: 52 is H.264 5.2 and 153 is HEVC 5.1.
    level: f64,
    width: u64,
    height: u64,
    bitrate: u64,
    /// In a second. Without it the level says enough.
    pixels: Option<f64>,
}

impl Tv {
    /// An Apple TV 4K, which does not name its decoders.
    pub(super) fn apple(hdr: bool) -> Self {
        let decoder = |level| {
            Some(Decoder {
                level,
                width: 4096,
                height: 2304,
                // Far above any film on a home server, and within what the decoder takes.
                bitrate: 160_000_000,
                pixels: None,
            })
        };
        Self {
            h264: decoder(52.0),
            hevc: decoder(153.0),
            hevc10: decoder(153.0),
            aac: 8,
            ac3: 8,
            eac3: 8,
            hdr10: hdr,
            hlg: hdr,
            fmp4: true,
            fps: None,
        }
    }

    /// An iPhone. Apple's HLS authoring specification sets the limits: H.264 up to High 5.2
    /// (rule 1.3b), HEVC up to Main 10 level 5.1 in fragmented MP4 (1.5 and 1.6b), at most 60
    /// pictures in a second (1.19), and AAC, AC-3 and E-AC-3 with more than two channels (2.5).
    /// `hdr` is what `AVPlayer` says about the screen. Of Dolby Vision 7 and 8 the base layer
    /// is played, as on an Apple TV; profile 5 has none, so the server encodes it.
    pub(super) fn iphone(hdr: bool) -> Self {
        Self {
            fps: Some(60.0),
            ..Self::apple(hdr)
        }
    }

    /// Only AVPlayer takes its copies in fragmented MP4.
    pub(super) fn is_avplayer(&self) -> bool {
        self.fmp4
    }

    fn channels(&self, codec: &str) -> u64 {
        match codec {
            "aac" => self.aac,
            "ac3" => self.ac3,
            "eac3" => self.eac3,
            _ => 0,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Format {
    /// The part of the query after the ids.
    pub(super) query: String,
    pub(super) copies_video: bool,
}

impl Format {
    /// What the times of its segments count from.
    pub(super) fn clock(&self) -> super::tv_subtitles::Clock {
        if self.query.contains("SegmentContainer=mp4") {
            super::tv_subtitles::Clock::Film
        } else {
            super::tv_subtitles::Clock::TransportStream
        }
    }
}

/// Native container extension when AVPlayer can play the file directly over
/// HTTP byte ranges without HLS or server-side ffmpeg.
pub(super) fn direct_container(source: &Value, tv: &Tv, safe: bool) -> Option<&'static str> {
    if safe || !tv.is_avplayer() {
        return None;
    }
    if source["SupportsDirectPlay"] == false {
        return None;
    }
    if source["Protocol"].as_str().is_some_and(|p| p != "File") {
        return None;
    }
    let container = source["Container"].as_str()?;
    let mut ext = None;
    for part in container.split(',').map(|s| s.trim().to_ascii_lowercase()) {
        match part.as_str() {
            "mp4" => {
                ext = Some("mp4");
                break;
            }
            "m4v" if ext.is_none() => ext = Some("m4v"),
            "mov" if ext.is_none() => ext = Some("mov"),
            _ => (),
        }
    }
    let ext = ext?;
    let video = first(source, "Video", |_| true)?;
    if !plays(video, tv) {
        return None;
    }
    let audio = first(source, "Audio", |audio| {
        audio["Channels"].as_u64() > Some(0)
    })
    .or_else(|| first(source, "Audio", |_| true));
    if let Some(audio) = audio {
        let codec = audio["Codec"].as_str().unwrap_or("").to_ascii_lowercase();
        let channels = audio["Channels"].as_u64();
        if !channels.is_some_and(|n| (1..=tv.channels(&codec)).contains(&n)) {
            return None;
        }
    }
    Some(ext)
}

/// `safe`: a copy has failed before.
pub(super) fn choose(source: &Value, tv: &Tv, safe: bool) -> Format {
    let video = first(source, "Video", |_| true);
    let Some(video) = video.filter(|video| !safe && plays(video, tv)) else {
        let mut query = "VideoCodec=h264&AudioCodec=aac&VideoBitrate=12000000&AudioBitrate=192000\
                    &MaxAudioChannels=2&MaxWidth=1920&MaxHeight=1080&SegmentContainer=ts\
                    &SegmentLength=4&MinSegments=1&BreakOnNonKeyFrames=true&RequireAvc=true\
                    &MaxVideoBitDepth=8&EnableAutoStreamCopy=true"
            .to_owned();
        // Without it the server could still copy a faster H.264 film.
        if let Some(most) = tv.fps {
            query.push_str(&format!("&MaxFramerate={most}"));
        }
        return Format {
            query,
            copies_video: false,
        };
    };
    // The first codec is what the server would encode to if it disagreed.
    let container = if tv.fmp4 { "mp4" } else { "ts" };
    let mut query = format!(
        "VideoCodec=h264,hevc&hevc-rangetype=SDR,HDR10,HDR10Plus,HLG\
         &MaxVideoBitDepth=10&RequireAvc=true&SegmentContainer={container}&SegmentLength=6\
         &MinSegments=1&BreakOnNonKeyFrames=false&EnableAutoStreamCopy=true"
    );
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
        codec if channels.is_some_and(|n| (1..=tv.channels(codec)).contains(&n)) => {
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

fn plays(video: &Value, tv: &Tv) -> bool {
    let text = |key: &str| video[key].as_str().unwrap_or("");
    let within = |key: &str, most: u64| video[key].as_u64().is_some_and(|n| n > 0 && n <= most);
    if video["IsInterlaced"] == true || video["IsAnamorphic"] == true {
        return false;
    }
    if tv
        .fps
        .is_some_and(|most| rate(video).is_some_and(|rate| rate > most))
    {
        return false;
    }
    let fits = |decoder: Option<Decoder>| {
        decoder.is_some_and(|most| {
            within("Width", most.width)
                && within("Height", most.height)
                && video["Level"].as_f64().is_none_or(|n| n <= most.level)
                && video["BitRate"].as_u64().is_none_or(|n| n <= most.bitrate)
                && most.pixels.is_none_or(|most| pixels(video) <= most)
        })
    };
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
                && fits(tv.h264)
        }
        "hevc" => {
            fits(match text("Profile") {
                "Main" => tv.hevc,
                "Main 10" => tv.hevc10,
                _ => None,
            }) && matches!(text("PixelFormat"), "" | "yuv420p" | "yuv420p10le")
                && video["BitDepth"].as_u64().is_none_or(|bits| bits <= 10)
                && match range {
                    "SDR" => true,
                    // Dolby Vision 7 and 8 carry a base layer that is HDR10 or HLG by
                    // itself. Without DOVI in the request the server labels it as that.
                    "HDR10"
                    | "HDR10Plus"
                    | "DOVIWithHDR10"
                    | "DOVIWithHDR10Plus"
                    | "DOVIWithEL"
                    | "DOVIWithELHDR10Plus" => tv.hdr10,
                    "HLG" | "DOVIWithHLG" => tv.hlg,
                    // Profile 5 has no such layer.
                    _ => false,
                }
        }
        _ => false,
    }
}

fn number(video: &Value, key: &str) -> Option<f64> {
    video[key].as_f64().filter(|n| *n > 0.0)
}

fn rate(video: &Value) -> Option<f64> {
    number(video, "RealFrameRate").or_else(|| number(video, "AverageFrameRate"))
}

/// In a second, at the rate the film has or else at the highest usual one.
fn pixels(video: &Value) -> f64 {
    let size = |key| number(video, key).unwrap_or(0.0);
    size("Width") * size("Height") * rate(video).unwrap_or(60.0)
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
        on(&Tv::apple(hdr), video, audio)
    }

    fn on(tv: &Tv, video: Value, audio: Value) -> Format {
        choose(&json!({"MediaStreams":[audio,video]}), tv, false)
    }

    /// A TV box with a 4K decoder for HEVC and a smaller one for H.264, on an HDR10 screen
    /// behind a receiver for Dolby Digital.
    fn a_box(changes: Value) -> Tv {
        let hevc = json!({"level":153,"width":3840,"height":2160,"bitrate":100_000_000,
            "pixels":3840.0 * 2160.0 * 60.0});
        let tv = json!({"hevc":hevc,"hevc10":hevc,"aac":8,"ac3":6,"hdr10":true,
            "h264":{"level":42,"width":1920,"height":1088,"bitrate":60_000_000,
                "pixels":1920.0 * 1088.0 * 60.0}});
        serde_json::from_value(with(tv, changes)).unwrap()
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
        assert_eq!(choose(&json!({}), &Tv::apple(true), false).query, today);
        // An SDR screen gets the server's tone mapping, and a copy that failed is not repeated.
        assert_eq!(ask(hevc("HDR10"), audio("aac", 2), false).query, today);
        assert!(ask(hevc("SDR"), audio("aac", 2), false).copies_video);
        let failed = choose(&json!({"MediaStreams":[h264()]}), &Tv::apple(true), true);
        assert_eq!(failed.query, today);
    }

    #[test]
    fn an_iphone_gets_copies_of_what_it_plays_and_nothing_faster_than_60_pictures() {
        let phone = |video: Value, hdr: bool| on(&Tv::iphone(hdr), video, audio("eac3", 6));
        for video in [
            h264(),
            hevc("SDR"),
            hevc("HDR10"),
            hevc("HLG"),
            hevc("DOVIWithHDR10"),
        ] {
            let format = phone(video.clone(), true);
            assert!(format.copies_video, "{video}");
            assert!(format.query.contains("SegmentContainer=mp4"));
            assert!(format.query.contains("AudioCodec=eac3&MaxAudioChannels=8"));
            // It is not named before it has been seen to work on a phone.
            assert!(!format.query.contains("av1"), "{}", format.query);
        }
        for video in [
            hevc("DOVI"),
            with(h264(), json!({"Codec":"av1","Profile":"Main"})),
            with(h264(), json!({"RealFrameRate":119.88})),
            with(h264(), json!({"AverageFrameRate":120.0})),
        ] {
            assert!(!phone(video.clone(), true).copies_video, "{video}");
        }
        assert!(!phone(hevc("HDR10"), false).copies_video);
        // Not even through the request for an encoded one, which lets the server copy too.
        let slow = phone(with(h264(), json!({"RealFrameRate":119.88})), true).query;
        assert!(slow.ends_with("&MaxFramerate=60"), "{slow}");
        for rate in [23.976, 59.94, 60.0] {
            assert!(phone(with(h264(), json!({"RealFrameRate":rate})), true).copies_video);
        }
        // An Apple TV is asked nothing new.
        let fast = with(h264(), json!({"RealFrameRate":119.88}));
        assert!(ask(fast.clone(), audio("aac", 2), true).copies_video);
        let failed = json!({"MediaStreams":[fast]});
        let failed = choose(&failed, &Tv::apple(true), true).query;
        assert!(!failed.contains("MaxFramerate"));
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
            choose(&two, &Tv::apple(true), false)
                .query
                .contains("AudioCodec=aac&AudioBitrate")
        );
    }

    #[test]
    fn a_tv_that_names_its_decoders_gets_only_what_they_take() {
        let aac = || audio("aac", 2);
        let copied = |changes: Value, video: Value| on(&a_box(changes), video, aac()).copies_video;
        let main = || {
            with(
                hevc("SDR"),
                json!({"Profile":"Main","PixelFormat":"yuv420p","BitDepth":8}),
            )
        };
        assert!(copied(json!({}), h264()));
        let query = on(&a_box(json!({})), h264(), aac()).query;
        assert!(query.contains("&SegmentContainer=ts&"), "{query}");
        assert!(copied(
            json!({}),
            with(hevc("HDR10"), json!({"RealFrameRate":59.94}))
        ));
        // No decoder, no 10-bit one, and no names at all.
        assert!(!copied(json!({"h264":null}), h264()));
        assert!(!copied(json!({"hevc":null}), main()));
        assert!(!copied(json!({"hevc10":null}), hevc("SDR")));
        assert!(copied(json!({"hevc10":null}), main()));
        assert!(!on(&Tv::default(), h264(), aac()).copies_video);
        // Larger, of a higher level, or with more bits or pictures than the decoder takes.
        let limits = [
            json!({"Width":2560,"Height":720,"RealFrameRate":24}),
            json!({"Width":1280,"Height":1200,"RealFrameRate":24}),
            json!({"Level":50}),
            json!({"BitRate":61_000_000}),
            json!({"RealFrameRate":120}),
            json!({"AverageFrameRate":120}),
        ];
        for limit in limits {
            assert!(!copied(json!({}), with(h264(), limit.clone())), "{limit}");
        }
        // 4K at an unknown rate may be 60 pictures a second.
        let slow = json!({"hevc10":{"level":153,"width":3840,"height":2160,"bitrate":100_000_000,
            "pixels":3840.0 * 2160.0 * 30.0}});
        assert!(!copied(slow.clone(), hevc("HDR10")));
        assert!(copied(
            slow,
            with(hevc("HDR10"), json!({"RealFrameRate":23.976}))
        ));
    }

    #[test]
    fn a_tv_gets_only_the_hdr_its_screen_shows() {
        for (range, hdr10, hlg) in [
            ("SDR", true, true),
            ("HDR10", true, false),
            ("HDR10Plus", true, false),
            ("DOVIWithHDR10", true, false),
            ("DOVIWithEL", true, false),
            ("HLG", false, true),
            ("DOVIWithHLG", false, true),
        ] {
            for (screen, expected) in [("hdr10", hdr10), ("hlg", hlg)] {
                let mut screens = json!({"hdr10":false,"hlg":false});
                screens[screen] = true.into();
                let format = on(&a_box(screens), hevc(range), audio("aac", 2));
                assert_eq!(format.copies_video, expected, "{range} on {screen}");
            }
        }
    }

    #[test]
    fn a_tv_gets_only_the_sound_it_or_its_receiver_plays() {
        let query = |codec, channels| on(&a_box(json!({})), h264(), audio(codec, channels)).query;
        let stereo = "&AudioCodec=aac&AudioBitrate=192000&MaxAudioChannels=2";
        assert!(query("ac3", 6).ends_with("&AudioCodec=ac3&MaxAudioChannels=8"));
        assert!(query("aac", 8).ends_with("&AudioCodec=aac&MaxAudioChannels=8"));
        for (codec, channels) in [("eac3", 6), ("ac3", 8), ("dts", 6)] {
            assert!(query(codec, channels).ends_with(stereo), "{codec}");
        }
    }

    #[test]
    fn avplayer_direct_plays_native_mp4_and_keeps_hls_for_other_files() {
        let iphone = Tv::iphone(true);
        let mp4 = |video: Value, sound: Value| {
            json!({
                "Container": "mov,mp4,m4a,3gp,3g2,mj2",
                "Protocol": "File",
                "SupportsDirectPlay": true,
                "MediaStreams": [video, sound],
            })
        };
        assert_eq!(
            direct_container(&mp4(h264(), audio("aac", 2)), &iphone, false),
            Some("mp4")
        );
        assert_eq!(
            direct_container(&mp4(hevc("HDR10"), audio("eac3", 6)), &iphone, false),
            Some("mp4")
        );
        // Safe retry falls back to HLS transcode.
        assert_eq!(
            direct_container(&mp4(h264(), audio("aac", 2)), &iphone, true),
            None
        );
        // Unsupported audio (DTS / FLAC) must not direct-play silently.
        assert_eq!(
            direct_container(&mp4(h264(), audio("dts", 6)), &iphone, false),
            None
        );
        assert_eq!(
            direct_container(&mp4(hevc("HDR10"), audio("flac", 2)), &iphone, false),
            None
        );
        // MKV is not an AVPlayer-native container.
        let mkv = json!({
            "Container": "mkv",
            "Protocol": "File",
            "SupportsDirectPlay": true,
            "MediaStreams": [h264(), audio("aac", 2)],
        });
        assert_eq!(direct_container(&mkv, &iphone, false), None);
        // Non-AVPlayer boxes (Android TV / Media3) stay on HLS.
        assert_eq!(
            direct_container(&mp4(h264(), audio("aac", 2)), &a_box(json!({})), false),
            None
        );
    }
}
