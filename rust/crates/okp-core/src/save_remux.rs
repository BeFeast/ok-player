//! Chapters and page facts inside a saved video: what ffmpeg is told and how its result is
//! checked. The streams are copied as they are, never encoded again. Running the tool is the
//! business of `okp_session::save_video`.

use std::ffi::OsString;
use std::path::Path;

use crate::page_facts::{PageChapter, PageFacts};
use crate::time_code;
use crate::url_resolver::{ResolvedChapter, chapters_to_ffmetadata, escape_ffmetadata};
use crate::youtube_access::is_video_title;

const FFMETADATA_HEADER: &str = ";FFMETADATA1\n";
/// How much the length may differ after the copy, in seconds. A container rounds, and a sound
/// track that began before zero moves; a video that lost its end differs by more.
const LENGTH_TOLERANCE: f64 = 1.0;
/// ffmpeg calls a cover a video stream with this mark.
const PICTURE: &str = "Picture: ";

/// A kind of file that can carry chapters.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemuxContainer {
    Matroska,
    WebM,
    Mp4,
}

impl RemuxContainer {
    /// `None` for a file that is saved as it is.
    #[must_use]
    pub fn from_extension(extension: &str) -> Option<Self> {
        match extension.to_ascii_lowercase().as_str() {
            "mkv" | "mka" => Some(Self::Matroska),
            "webm" => Some(Self::WebM),
            "mp4" | "m4v" | "m4a" => Some(Self::Mp4),
            _ => None,
        }
    }

    /// WebM has no place for a picture.
    #[must_use]
    pub const fn takes_cover(self) -> bool {
        !matches!(self, Self::WebM)
    }

    const fn demuxer(self) -> &'static str {
        match self {
            Self::Matroska | Self::WebM => "matroska",
            Self::Mp4 => "mov",
        }
    }

    const fn muxer(self) -> &'static str {
        match self {
            Self::Matroska => "matroska",
            Self::WebM => "webm",
            Self::Mp4 => "mp4",
        }
    }
}

/// What ffmpeg says about a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaOutline {
    pub duration: Option<f64>,
    /// `Video: h264`, `Audio: opus`, … in the order of the file.
    pub streams: Vec<String>,
    pub chapters: usize,
}

impl MediaOutline {
    /// Read what `ffmpeg -i` prints about its only input.
    #[must_use]
    pub fn parse(stderr: &str) -> Self {
        let mut outline = Self::default();
        for line in stderr.lines().map(str::trim) {
            if let Some(rest) = line.strip_prefix("Duration: ") {
                let length = rest.split(',').next().unwrap_or_default();
                outline.duration = outline
                    .duration
                    .or_else(|| time_code::parse(Some(length.trim())))
                    .filter(|length| *length > 0.0);
            } else if line.starts_with("Chapter #0:") {
                outline.chapters += 1;
            } else if let Some(rest) = line.strip_prefix("Stream #0:")
                && let Some(stream) = ["Video: ", "Audio: ", "Subtitle: ", "Attachment: ", "Data: "]
                    .into_iter()
                    .filter_map(|kind| rest.find(kind).map(|at| (at, kind)))
                    .min()
                    .map(|(at, kind)| {
                        let codec = rest[at + kind.len()..]
                            .split([' ', ','])
                            .next()
                            .unwrap_or_default();
                        let kind = if rest.ends_with("(attached pic)") {
                            PICTURE
                        } else {
                            kind
                        };
                        format!("{kind}{codec}")
                    })
            {
                outline.streams.push(stream);
            }
        }
        outline
    }

    #[must_use]
    pub fn has_picture(&self) -> bool {
        self.count(PICTURE) > 0
    }

    fn count(&self, kind: &str) -> usize {
        self.streams
            .iter()
            .filter(|stream| stream.starts_with(kind))
            .count()
    }

    /// Whether `copy` has every stream of this file, its whole length, and chapters.
    #[must_use]
    pub fn is_kept_by(&self, copy: &Self) -> bool {
        let (Some(length), Some(copied)) = (self.duration, copy.duration) else {
            return false;
        };
        !self.streams.is_empty()
            && copy.streams.starts_with(&self.streams)
            && (length - copied).abs() <= LENGTH_TOLERANCE
            && copy.chapters > 0
    }
}

/// The arguments that make ffmpeg describe `file` and stop. It then exits with an error, because
/// it was not told what to write.
#[must_use]
pub fn outline_args(container: RemuxContainer, file: &Path) -> Vec<OsString> {
    let mut args = common_args();
    args.extend(input(container.demuxer(), file));
    args
}

/// The page as an ffmetadata document; `title` is for a page that names none. `None` when no chapter lies within `duration`: such a
/// video is saved as it is.
#[must_use]
pub fn page_ffmetadata(facts: &PageFacts, title: &str, duration: f64) -> Option<String> {
    let chapters: Vec<ResolvedChapter> = facts
        .chapters
        .iter()
        .filter(|chapter| chapter.start < duration)
        .map(|PageChapter { start, title }| ResolvedChapter {
            start: *start,
            title: title.clone(),
        })
        .collect();
    let chapters = chapters_to_ffmetadata(&chapters, Some(duration))?;
    // The name of the file may come from an address.
    let title = Some(title).filter(|title| is_video_title(title));
    let mut document = String::from(FFMETADATA_HEADER);
    for (name, value) in [
        ("title", facts.title.as_deref().or(title)),
        ("artist", facts.channel.as_deref()),
        ("date", facts.published.as_deref()),
        ("description", facts.description.as_deref()),
    ] {
        if let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) {
            let value: String = value
                .chars()
                .filter(|c| *c == '\n' || !c.is_control())
                .collect();
            document.push_str(&format!("{name}={}\n", escape_ffmetadata(&value)));
        }
    }
    document.push_str(chapters.strip_prefix(FFMETADATA_HEADER)?);
    Some(document)
}

/// The files of one run. `cover` is a JPEG.
pub struct RemuxFiles<'a> {
    pub source: &'a Path,
    pub metadata: &'a Path,
    pub cover: Option<&'a Path>,
    /// An empty file of ours, which ffmpeg overwrites.
    pub output: &'a Path,
}

/// The arguments that copy every stream of the source, described by `outline`, together with the
/// chapters, the page facts and the picture. Progress goes to standard output.
#[must_use]
pub fn remux_args(
    container: RemuxContainer,
    outline: &MediaOutline,
    files: &RemuxFiles<'_>,
) -> Vec<OsString> {
    let cover = files.cover.filter(|_| container.takes_cover());
    let mut args = common_args();
    // The output is ours, and a source that cannot be read to its end is no success.
    args.extend(words(&["-v", "error", "-xerror", "-y"]));
    args.extend(input(container.demuxer(), files.source));
    args.extend(input("ffmetadata", files.metadata));
    if container == RemuxContainer::Mp4
        && let Some(cover) = cover
    {
        args.extend(input("jpeg_pipe", cover));
        args.extend(words(&["-map", "0", "-map", "2:v"]));
        args.push(format!("-disposition:v:{}", outline.count("Video: ")).into());
        args.push("attached_pic".into());
    } else {
        args.extend(words(&["-map", "0"]));
    }
    // Unless some disposition is named, ffmpeg marks the first of several tracks as the default,
    // and a player would begin to show subtitles nobody asked for. This one changes nothing.
    args.extend(words(&["-disposition:0", "-karaoke"]));
    args.extend(words(&[
        "-c",
        "copy",
        "-strict",
        "experimental",
        // The first one wins where both name the same tag.
        "-map_metadata",
        "1",
        "-map_metadata",
        "0",
        "-map_chapters",
        "1",
    ]));
    if container == RemuxContainer::Matroska
        && let Some(cover) = cover
    {
        let stream = format!("-metadata:s:t:{}", outline.count("Attachment: "));
        args.push("-attach".into());
        args.push(cover.into());
        for tag in ["mimetype=image/jpeg", "filename=cover.jpg"] {
            args.push(stream.clone().into());
            args.push(tag.into());
        }
    }
    if container == RemuxContainer::Mp4 {
        // As yt-dlp writes it: what reads the file from its beginning can play it at once.
        args.extend(words(&["-movflags", "+faststart"]));
    }
    args.extend(words(&["-progress", "pipe:1", "-nostats", "-f"]));
    args.push(container.muxer().into());
    args.push(file_url(files.output));
    args
}

/// The arguments that put every stream of `source` a Matroska file can hold into `output`,
/// the way `yt-dlp --remux-video mkv` does. The source is found by its content: a page can
/// give any container.
#[must_use]
pub fn matroska_args(source: &Path, output: &Path) -> Vec<OsString> {
    let mut args = common_args();
    args.extend(words(&["-v", "error", "-xerror", "-y"]));
    args.extend(words(&["-protocol_whitelist", "file", "-i"]));
    args.push(file_url(source));
    args.extend(words(&[
        "-map",
        "0",
        "-dn",
        "-ignore_unknown",
        "-c",
        "copy",
        "-strict",
        "experimental",
        "-progress",
        "pipe:1",
        "-nostats",
        "-f",
        "matroska",
    ]));
    args.push(file_url(output));
    args
}

fn common_args() -> Vec<OsString> {
    words(&["-nostdin", "-hide_banner"])
}

fn words(words: &[&str]) -> Vec<OsString> {
    words.iter().map(OsString::from).collect()
}

/// Only this file, read as what it is: a saved file cannot make ffmpeg open an address.
fn input(demuxer: &str, file: &Path) -> Vec<OsString> {
    let mut args = words(&["-protocol_whitelist", "file", "-f", demuxer, "-i"]);
    args.push(file_url(file));
    args
}

/// No part of the path is syntax for ffmpeg.
fn file_url(file: &Path) -> OsString {
    let mut url = OsString::from("file:");
    url.push(file);
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    const MP4: &str = "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'file:a.mp4':
  Metadata:
    title           : Stream #0:7: Video: fake
  Duration: 00:01:04.04, start: 0.000000, bitrate: 118 kb/s
  Chapters:
    Chapter #0:0: start 0.000000, end 2.000000
      Metadata:
        title           : Duration: 09:00:00
    Chapter #0:1: start 2.000000, end 64.000000
  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p (default)
    Metadata:
      handler_name    : Audio: none
  Stream #0:1[0x2](eng): Audio: opus, 48000 Hz (default)
  Stream #0:2[0x4](eng): Data: bin_data (text / 0x74786574), 0 kb/s
  Stream #0:3[0x0]: Video: mjpeg (Baseline), 64x64, 90k tbn (attached pic)
At least one output file must be specified";

    #[test]
    fn an_outline_reads_the_file_and_not_its_titles() {
        assert_eq!(
            MediaOutline::parse(MP4),
            MediaOutline {
                duration: Some(64.04),
                streams: [
                    "Video: h264",
                    "Audio: opus",
                    "Data: bin_data",
                    "Picture: mjpeg"
                ]
                .map(str::to_owned)
                .to_vec(),
                chapters: 2,
            }
        );
        assert_eq!(
            MediaOutline::parse("garbage: Invalid data found when processing input"),
            MediaOutline::default()
        );
    }

    #[test]
    fn a_copy_that_lost_something_is_refused() {
        let source = MediaOutline {
            duration: Some(600.0),
            streams: vec!["Video: vp9".to_owned(), "Audio: opus".to_owned()],
            chapters: 0,
        };
        let mut copy = source.clone();
        assert!(!source.is_kept_by(&copy), "without chapters");
        copy.chapters = 3;
        copy.streams.push("Picture: mjpeg".to_owned());
        copy.duration = Some(600.04);
        assert!(source.is_kept_by(&copy));

        for broken in [
            MediaOutline {
                duration: Some(590.0),
                ..copy.clone()
            },
            MediaOutline {
                duration: None,
                ..copy.clone()
            },
            MediaOutline {
                streams: vec!["Video: vp9".to_owned()],
                ..copy.clone()
            },
        ] {
            assert!(!source.is_kept_by(&broken), "{broken:?}");
        }
        assert!(!MediaOutline::default().is_kept_by(&copy));
    }

    #[test]
    fn the_document_holds_the_page_and_the_chapters_inside_the_video() {
        let facts = PageFacts {
            channel: Some("A=B".to_owned()),
            published: Some("2024-03-02".to_owned()),
            description: Some("First\r\n;second #tag\u{0}".to_owned()),
            chapters: [0.0, 30.0, 90.0]
                .map(|start| PageChapter {
                    start,
                    title: Some(format!("At {start}")),
                })
                .to_vec(),
            ..PageFacts::default()
        };

        assert_eq!(
            page_ffmetadata(&facts, "Name of the file", 60.0).as_deref(),
            Some(
                ";FFMETADATA1\ntitle=Name of the file\nartist=A\\=B\ndate=2024-03-02\n\
                 description=First\\\n\\;second \\#tag\n\
                 [CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=30000\ntitle=At 0\n\
                 [CHAPTER]\nTIMEBASE=1/1000\nSTART=30000\nEND=60000\ntitle=At 30\n"
            )
        );
        assert_eq!(page_ffmetadata(&PageFacts::default(), "Name", 60.0), None);
        let address = "https://r1.googlevideo.com/videoplayback?sig=x";
        let document = page_ffmetadata(&facts, address, 60.0).unwrap();
        assert!(!document.contains("sig"), "{document}");
    }

    #[test]
    fn only_containers_with_chapters_are_rewritten() {
        for (extension, container) in [
            ("MKV", Some(RemuxContainer::Matroska)),
            ("webm", Some(RemuxContainer::WebM)),
            ("mp4", Some(RemuxContainer::Mp4)),
            ("wav", None),
            ("ts", None),
            ("", None),
        ] {
            assert_eq!(RemuxContainer::from_extension(extension), container);
        }
    }
}
