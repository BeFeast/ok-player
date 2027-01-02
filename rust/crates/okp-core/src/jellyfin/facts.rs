//! What a file is made of, as lines to read: `[{"name":"Video","value":"3840 × 2160 · HEVC"}]`.
//! Only what the server says. A line without a value is left out.

use serde_json::{Value, json};

fn number(row: &Value, key: &str) -> Option<f64> {
    row[key].as_f64().filter(|n| n.is_finite() && *n > 0.0)
}

/// 24, 23.976 and 29.97, and not 23.976024.
fn short(number: f64, places: usize) -> String {
    let text = format!("{number:.places$}");
    if !text.contains('.') {
        return text;
    }
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn codec(row: &Value) -> Option<String> {
    let name = row["Codec"].as_str()?.trim().to_ascii_lowercase();
    let known = match name.as_str() {
        "h264" | "avc" => "H.264",
        "hevc" | "h265" => "HEVC",
        "mpeg2video" => "MPEG-2",
        "mpeg4" => "MPEG-4",
        "prores" => "ProRes",
        "vc1" => "VC-1",
        "eac3" => "Dolby Digital Plus",
        "ac3" => "Dolby Digital",
        "truehd" => "Dolby TrueHD",
        "dts" => match row["Profile"].as_str() {
            Some(profile) if profile.starts_with("DTS") => return Some(profile.to_owned()),
            _ => "DTS",
        },
        "opus" => "Opus",
        "vorbis" => "Vorbis",
        name if name.starts_with("pcm_") => "PCM",
        "" => return None,
        _ if name.len() > 24 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => {
            return None;
        }
        _ => return Some(name.to_ascii_uppercase()),
    };
    Some(known.to_owned())
}

/// The picture of a screen that shows more than the usual brightness.
fn range(video: &Value) -> Option<&'static str> {
    match video["VideoRangeType"].as_str()? {
        "HDR10" => Some("HDR10"),
        "HDR10Plus" => Some("HDR10+"),
        "HLG" => Some("HLG"),
        name if name.starts_with("DOVI") && name != "DOVIInvalid" => Some("Dolby Vision"),
        _ => None,
    }
}

fn channels(audio: &Value) -> Option<String> {
    let count = audio["Channels"]
        .as_u64()
        .filter(|n| (1..=64).contains(n))?;
    Some(match (count, audio["ChannelLayout"].as_str()) {
        (1, _) => "Mono".to_owned(),
        (2, _) => "Stereo".to_owned(),
        (_, Some(layout))
            if layout.len() <= 8 && layout.starts_with(|c: char| c.is_ascii_digit()) =>
        {
            layout.to_owned()
        }
        (6, _) => "5.1".to_owned(),
        (8, _) => "7.1".to_owned(),
        (count, _) => format!("{count} channels"),
    })
}

fn rate(bits: f64) -> String {
    if bits >= 1e6 {
        format!("{} Mbps", short(bits / 1e6, 1))
    } else {
        format!("{} kbps", short(bits / 1e3, 0))
    }
}

fn size(bytes: f64) -> String {
    if bytes >= 1e9 {
        format!("{} GB", short(bytes / 1e9, 2))
    } else {
        format!("{} MB", short((bytes / 1e6).max(0.1), 1))
    }
}

fn length(source: &Value) -> Option<String> {
    let seconds = number(source, "RunTimeTicks")? as u64 / 10_000_000;
    let (hours, minutes, rest) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    Some(if hours > 0 {
        format!("{hours}:{minutes:02}:{rest:02}")
    } else {
        format!("{minutes}:{rest:02}")
    })
}

fn stream<'a>(source: &'a Value, kind: &str) -> Option<&'a Value> {
    let rows = || {
        let all = source["MediaStreams"].as_array().into_iter().flatten();
        all.filter(|row| row["Type"] == kind)
    };
    let main = source["DefaultAudioStreamIndex"].as_u64();
    rows()
        .find(|row| kind == "Audio" && main.is_some() && row["Index"].as_u64() == main)
        .or_else(|| rows().next())
}

fn joined(parts: impl IntoIterator<Item = Option<String>>) -> Option<String> {
    let parts: Vec<_> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn lines(rows: impl IntoIterator<Item = (&'static str, Option<String>)>) -> Vec<Value> {
    rows.into_iter()
        .filter_map(|(name, value)| Some(json!({"name":name,"value":value?})))
        .collect()
}

/// What a sound is: "Dolby TrueHD · 7.1".
pub(super) fn sound(audio: &Value) -> Option<String> {
    joined([codec(audio), channels(audio)])
}

/// One version of a film, an episode or another video. `container` is its name in the player.
pub(super) fn video(source: &Value, container: &str) -> Vec<Value> {
    let picture = stream(source, "Video").and_then(|video| {
        let frame = number(video, "Width").zip(number(video, "Height"));
        let rate = number(video, "RealFrameRate").or_else(|| number(video, "AverageFrameRate"));
        joined([
            frame.map(|(width, height)| format!("{width} × {height}")),
            codec(video),
            range(video).map(str::to_owned),
            rate.map(|rate| format!("{} fps", short(rate, 3))),
        ])
    });
    let sound = stream(source, "Audio").and_then(sound);
    lines([
        ("Video", picture),
        ("Audio", sound),
        ("Bitrate", number(source, "Bitrate").map(rate)),
        ("Size", number(source, "Size").map(size)),
        ("Length", length(source)),
        ("Container", Some(container.to_ascii_uppercase())),
    ])
}

/// A song. Nothing when the server has several files of it, as it does not say which one plays.
pub(super) fn song(row: &Value) -> Vec<Value> {
    let Some([source]) = row["MediaSources"].as_array().map(Vec::as_slice) else {
        return vec![];
    };
    let Some(audio) = stream(source, "Audio") else {
        return vec![];
    };
    let bitrate = number(audio, "BitRate").or_else(|| number(source, "Bitrate"));
    lines([
        ("Format", codec(audio)),
        (
            "Bitrate",
            bitrate.map(|bits| format!("{} kbps", short(bits / 1e3, 0))),
        ),
        (
            "Sample rate",
            number(audio, "SampleRate").map(|rate| format!("{} kHz", short(rate / 1e3, 1))),
        ),
        (
            "Bit depth",
            number(audio, "BitDepth").map(|bits| format!("{bits} bit")),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(rows: &[Value]) -> Vec<(&str, &str)> {
        let text = |row: &'_ Value, key: &str| row[key].as_str().map(str::to_owned);
        assert!(rows.iter().all(|row| text(row, "name").is_some()));
        rows.iter()
            .map(|row| {
                (
                    row["name"].as_str().unwrap(),
                    row["value"].as_str().unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn a_film_tells_what_its_file_is_made_of() {
        let source = json!({"Size":61_420_000_000_u64,"Bitrate":48_630_000,
            "RunTimeTicks":99_600_000_000_u64,"DefaultAudioStreamIndex":2,"MediaStreams":[
            {"Type":"Video","Index":0,"Codec":"hevc","Width":3840,"Height":1608,
                "VideoRangeType":"DOVIWithHDR10","RealFrameRate":23.976025},
            {"Type":"Audio","Index":1,"Codec":"ac3","Channels":6},
            {"Type":"Audio","Index":2,"Codec":"truehd","Channels":8,"ChannelLayout":"7.1"}]});
        let rows = video(&source, "mkv");
        let expected = [
            ("Video", "3840 × 1608 · HEVC · Dolby Vision · 23.976 fps"),
            ("Audio", "Dolby TrueHD · 7.1"),
            ("Bitrate", "48.6 Mbps"),
            ("Size", "61.42 GB"),
            ("Length", "2:46:00"),
            ("Container", "MKV"),
        ];
        assert_eq!(told(&rows), expected);
    }

    #[test]
    fn what_the_server_does_not_say_has_no_line() {
        let source = json!({"Size":0,"MediaStreams":[
            {"Type":"Video","Codec":"h264","VideoRangeType":"SDR","RealFrameRate":0}]});
        let rows = video(&source, "mp4");
        assert_eq!(told(&rows), [("Video", "H.264"), ("Container", "MP4")]);
        assert!(song(&json!({"Name":"Overture"})).is_empty());
    }

    #[test]
    fn a_song_tells_its_format_unless_it_has_several_files() {
        let file = json!({"Bitrate":2_900_000,"MediaStreams":[{"Type":"Audio","Codec":"flac",
            "BitRate":2_873_400,"SampleRate":44_100,"BitDepth":24,"Channels":2}]});
        let rows = song(&json!({"MediaSources":[file]}));
        let expected = [
            ("Format", "FLAC"),
            ("Bitrate", "2873 kbps"),
            ("Sample rate", "44.1 kHz"),
            ("Bit depth", "24 bit"),
        ];
        assert_eq!(told(&rows), expected);
        assert!(song(&json!({"MediaSources":[file, file]})).is_empty());
    }
}
