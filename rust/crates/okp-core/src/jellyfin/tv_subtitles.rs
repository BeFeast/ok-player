//! Subtitles of a film for AVPlayer: WebVTT renditions of the loopback stream.
//!
//! The server gives every text track as SubRip, whatever the film holds. Here it becomes
//! WebVTT on the clock of the picture. Which tracks there are comes from the film itself;
//! one without any plays as it did.
use super::Failure;
use crate::{
    playing_tracks::{PlayingTrack, TrackId},
    srt, subtitle_format,
    subtitle_kind::{SubtitleKind, kind_of},
    subtitle_sidecars::Language,
    subtitle_text,
};
use serde_json::Value;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Seconds of one part.
const PART: u32 = 60;
const MAX_TRACKS: usize = 64;
/// AVPlayer asks for all parts of a film at once. A server that refuses is asked once for them.
const REFUSED: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Track {
    index: u32,
    name: String,
    language: Option<String>,
    kind: SubtitleKind,
}

/// A track of pictures. The server draws it into the film when it is chosen.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct Pictures {
    index: u32,
    name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Report {
    /// Tracks to choose from. One with only the foreign lines of a film is not among them.
    tracks: usize,
    /// Tracks with only the foreign lines of a film.
    forced: usize,
    /// Tracks that are pictures, which this player cannot show by itself.
    pictures: usize,
    /// Those of them that the server can draw into the film.
    picture_tracks: Vec<Pictures>,
    /// The text of a chosen track is on its way from the server.
    pub(super) loading: bool,
    /// The text of the track chosen last did not come.
    failed: bool,
    /// The text of the track chosen last came, and there is not one line in it.
    silent: bool,
    /// Goes up when a text comes for a track that has been answered without it. AVPlayer keeps
    /// the empty parts until the shell chooses nothing and then the same track again.
    late: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Clock {
    /// Fragmented MP4 counts from the start of the film.
    #[default]
    Film,
    /// The server's MPEG-TS is ten seconds ahead of it.
    TransportStream,
}

enum Text {
    Unasked,
    Asked,
    Here(Arc<Vec<srt::SrtCue>>),
    Failed(Instant),
}

#[derive(Default)]
struct Loads {
    texts: Vec<Text>,
    /// The tracks that have been answered without their text.
    empty: HashSet<usize>,
    late: u32,
    last: Option<usize>,
}

/// How long to wait for a text that the server still takes out of the film.
///
/// A gateway in front of the server gives up after a minute or so, and the server goes on. That
/// answer is no refusal: the same request a little later gets the text.
pub(super) struct Patience {
    /// An error after this much waiting came from a gateway. A server that refuses does so at once.
    held: Duration,
    pause: Duration,
    /// From the first request.
    total: Duration,
}

impl Patience {
    pub(super) const SERVER: Self = Self {
        held: Duration::from_secs(20),
        pause: Duration::from_secs(2),
        total: Duration::from_secs(900),
    };

    pub(super) fn read(
        &self,
        read: impl Fn() -> Result<Vec<u8>, Failure>,
        wanted: impl Fn() -> bool,
    ) -> Result<Vec<u8>, Failure> {
        let begun = Instant::now();
        loop {
            let asked = Instant::now();
            let text = read();
            let is_held = matches!(text, Err(Failure::Unavailable)) && asked.elapsed() >= self.held;
            if !is_held || begun.elapsed() >= self.total || !wanted() {
                return text;
            }
            std::thread::sleep(self.pause);
        }
    }
}

/// The renditions of one open film.
#[derive(Default)]
pub(super) struct Subtitles {
    source: String,
    tracks: Vec<Track>,
    pictures: usize,
    picture_tracks: Vec<Pictures>,
    seconds: f64,
    clock: Clock,
    loads: Mutex<Loads>,
}

/// What a local name of the player stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asked {
    Playlist(usize),
    Part(usize, u32),
}

impl Subtitles {
    /// `source`: the edition of `PlaybackInfo` that plays. `id`: its checked name. `drawn`: the
    /// server draws a track into the film, and no other one belongs over it.
    pub(super) fn of(source: &Value, id: &str, clock: Clock, drawn: bool) -> Self {
        let seconds = source["RunTimeTicks"].as_u64().unwrap_or(0) as f64 / 1e7;
        let (tracks, pictures, picture_tracks) = tracks(&source["MediaStreams"]);
        // The parts of a film of unknown length cannot be listed.
        let tracks = if !drawn && seconds > 0.0 && seconds < 360_000.0 {
            tracks
        } else {
            Vec::new()
        };
        let texts = tracks.iter().map(|_| Text::Unasked).collect();
        Self {
            source: id.to_owned(),
            tracks,
            pictures,
            picture_tracks,
            seconds,
            clock,
            loads: Mutex::new(Loads {
                texts,
                ..Loads::default()
            }),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub(super) fn report(&self) -> Report {
        let loads = self.loads.lock().unwrap();
        let last = loads.last.map(|track| &loads.texts[track]);
        let forced = self.tracks.iter().filter(|track| track.kind.forced).count();
        Report {
            tracks: self.tracks.len() - forced,
            forced,
            pictures: self.pictures,
            picture_tracks: self.picture_tracks.clone(),
            loading: matches!(last, Some(Text::Asked)),
            failed: matches!(last, Some(Text::Failed(_))),
            silent: matches!(last, Some(Text::Here(cues)) if cues.is_empty()),
            late: loads.late,
        }
    }

    /// The rows of a list outside the player, "Off" first. The names are those in the playlist.
    pub(super) fn rows(&self, film: &str) -> Vec<PlayingTrack> {
        let rows = self.tracks.iter().map(|track| {
            let (index, language) = (track.index, track.language.as_deref().unwrap_or(""));
            let id = TrackId::of(film, &format!("subtitles {index} {language}"));
            let name = track.name.clone();
            PlayingTrack { id, name }
        });
        let off = (!self.tracks.is_empty()).then(|| PlayingTrack {
            id: TrackId::of(film, "subtitles off"),
            name: "Off".to_owned(),
        });
        off.into_iter().chain(rows).collect()
    }

    /// What the viewer looks for in vain in that list.
    pub(super) fn note(&self) -> Option<String> {
        match (self.tracks.is_empty(), self.pictures) {
            (true, 0) => Some("None for this video".to_owned()),
            (true, _) => Some("Pictures only, which this player cannot show".to_owned()),
            (false, 0) => None,
            (false, 1) => Some("1 more is pictures, which this player cannot show".to_owned()),
            (false, n) => Some(format!(
                "{n} more are pictures, which this player cannot show"
            )),
        }
    }

    /// The lines of the master playlist. `prefix` is the local directory.
    pub(super) fn media(&self, prefix: &str) -> String {
        let mut lines = String::new();
        for (at, track) in self.tracks.iter().enumerate() {
            let yes = |on| if on { "YES" } else { "NO" };
            lines.push_str(&format!(
                "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"{}\",DEFAULT=NO,AUTOSELECT=YES,FORCED={}",
                track.name,
                yes(track.kind.forced)
            ));
            if let Some(language) = &track.language {
                lines.push_str(&format!(",LANGUAGE=\"{language}\""));
            }
            if track.kind.hearing_impaired {
                lines.push_str(
                    ",CHARACTERISTICS=\"public.accessibility.transcribes-spoken-dialog,\
                     public.accessibility.describes-music-and-sound\"",
                );
            }
            lines.push_str(&format!(",URI=\"{prefix}/subtitles-{at}.m3u8\"\n"));
        }
        lines
    }

    /// `name` without the local directory.
    pub(super) fn asked(&self, name: &str) -> Option<Asked> {
        let name = name.strip_prefix("subtitles-")?;
        let track = |text: &str| {
            text.parse::<usize>()
                .ok()
                .filter(|track| *track < self.tracks.len())
        };
        if let Some(at) = name.strip_suffix(".m3u8") {
            return track(at).map(Asked::Playlist);
        }
        let (at, part) = name.strip_suffix(".vtt")?.split_once('-')?;
        let part = part.parse().ok().filter(|part| *part < self.parts())?;
        Some(Asked::Part(track(at)?, part))
    }

    fn parts(&self) -> u32 {
        (self.seconds / f64::from(PART)).ceil() as u32
    }

    pub(super) fn playlist(&self, prefix: &str, track: usize) -> String {
        let mut list = format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{PART}\n#EXT-X-MEDIA-SEQUENCE:0\n\
             #EXT-X-PLAYLIST-TYPE:VOD\n"
        );
        for part in 0..self.parts() {
            let length = (self.seconds - f64::from(part * PART)).min(f64::from(PART));
            list.push_str(&format!(
                "#EXTINF:{length:.3},\n{prefix}/subtitles-{track}-{part}.vtt\n"
            ));
        }
        list.push_str("#EXT-X-ENDLIST\n");
        list
    }

    /// The server's path to read now, for the first who asks for this track. Whoever gets it
    /// owes an answer to [`Self::arrived`]. A track that failed is asked for again when it is chosen
    /// again.
    pub(super) fn wanted(&self, item: uuid::Uuid, track: usize) -> Option<String> {
        let mut loads = self.loads.lock().unwrap();
        loads.last = Some(track);
        match loads.texts[track] {
            Text::Unasked => (),
            Text::Failed(at) if at.elapsed() >= REFUSED => (),
            Text::Failed(_) | Text::Asked | Text::Here(_) => return None,
        }
        loads.texts[track] = Text::Asked;
        Some(format!(
            "/Videos/{}/{}/Subtitles/{}/0/Stream.srt",
            item.simple(),
            self.source,
            self.tracks[track].index
        ))
    }

    /// The viewer chose a track. A text that was refused just now is asked for at once then; only the
    /// parts that AVPlayer asks for by itself wait for [`REFUSED`].
    pub(super) fn ask_again(&self) {
        for text in &mut self.loads.lock().unwrap().texts {
            if matches!(text, Text::Failed(_)) {
                *text = Text::Unasked;
            }
        }
    }

    pub(super) fn arrived(&self, track: usize, bytes: Result<Vec<u8>, Failure>) {
        let text = match bytes {
            // A track without a word is a track all the same.
            Ok(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => Text::Here(Arc::default()),
            Ok(bytes) => {
                let text = subtitle_text::decode(&bytes);
                if super::subtitles::valid_srt(&text) {
                    let mut cues = srt::parse(Some(&text));
                    cues.retain(srt::SrtCue::has_time);
                    direct(&mut cues);
                    Text::Here(Arc::new(cues))
                } else {
                    Text::Failed(Instant::now())
                }
            }
            Err(_) => Text::Failed(Instant::now()),
        };
        let mut loads = self.loads.lock().unwrap();
        if matches!(text, Text::Here(_)) && loads.empty.remove(&track) {
            loads.late = loads.late.wrapping_add(1);
        }
        loads.texts[track] = text;
    }

    /// One part, without a line as long as the text is not there. An answer that waits or
    /// refuses would hold the film: AVPlayer shows no picture before it has the first part, and
    /// stops later when the text falls behind.
    pub(super) fn part(&self, track: usize, part: u32) -> String {
        let mut loads = self.loads.lock().unwrap();
        let cues = match &loads.texts[track] {
            Text::Here(cues) => Arc::clone(cues),
            Text::Unasked | Text::Asked | Text::Failed(_) => {
                loads.empty.insert(track);
                Arc::default()
            }
        };
        drop(loads);
        self.vtt(&cues, part)
    }

    fn vtt(&self, cues: &[srt::SrtCue], part: u32) -> String {
        let clock = match self.clock {
            Clock::Film => 0,
            Clock::TransportStream => 900_000,
        };
        let mut text = format!("WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:{clock},LOCAL:00:00:00.000\n\n");
        let (from, to) = (f64::from(part * PART), f64::from((part + 1) * PART));
        // One that goes on into the next part belongs to both, with the same times.
        for cue in cues
            .iter()
            .filter(|cue| cue.start_seconds < to && cue.end_seconds > from)
        {
            text.push_str(&format!(
                "{} --> {}\n{}\n\n",
                time(cue.start_seconds),
                time(cue.end_seconds),
                cue.lines
            ));
        }
        text
    }
}

fn time(seconds: f64) -> String {
    let millis = (seconds.max(0.0) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        millis / 3_600_000,
        millis / 60_000 % 60,
        millis / 1000 % 60,
        millis % 1000
    )
}

/// The text as WebVTT writes it, each line laid out from its own side. A player takes the side
/// from the first letter, and a Hebrew line can begin with a name in Latin letters. A file
/// typed for a player that knows only left to right keeps its order that way. In a track of
/// another language only a line that is mostly Hebrew begins at the right.
fn direct(cues: &mut [srt::SrtCue]) {
    let texts = || cues.iter().map(|cue| cue.lines.as_str());
    let reordered = subtitle_text::is_reordered_for_left_to_right(texts());
    let hebrew = subtitle_text::is_mostly_right_to_left(texts());
    for cue in cues {
        let lines = cue.lines.lines().map(|line| {
            let right = hebrew || subtitle_text::is_mostly_right_to_left([line]);
            let line = line
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            if subtitle_text::has_right_to_left(&line) {
                let side = if right && !reordered {
                    '\u{200f}'
                } else {
                    '\u{200e}'
                };
                format!("{side}{line}")
            } else {
                line
            }
        });
        cue.lines = lines.collect::<Vec<_>>().join("\n");
    }
}

/// `wanted`, if it is a track of pictures in this film. The number can come from an earlier look
/// at the film, and the server would draw whatever has it now.
pub(super) fn drawable(source: &Value, wanted: Option<u32>) -> Option<u32> {
    let (_, _, pictures) = tracks(&source["MediaStreams"]);
    wanted.filter(|wanted| pictures.iter().any(|track| track.index == *wanted))
}

/// The text tracks in the order of the film, how many are pictures, and those of them that have a
/// number of their own.
fn tracks(streams: &Value) -> (Vec<Track>, usize, Vec<Pictures>) {
    let rows = streams.as_array().map(Vec::as_slice).unwrap_or_default();
    let rows = rows.iter().filter(|row| row["Type"] == "Subtitle");
    let (mut tracks, mut pictures) = (Vec::<Track>::new(), 0);
    let (mut names, mut indices) = (HashSet::new(), HashSet::new());
    let (mut picture_tracks, mut picture_names) = (Vec::<Pictures>::new(), HashSet::new());
    for row in rows {
        let codec = row["Codec"].as_str();
        let is_picture =
            row["IsTextSubtitleStream"] == false || subtitle_format::is_image_subtitle(codec);
        pictures += usize::from(is_picture);
        let Some(index) = row["Index"].as_u64().and_then(|n| u32::try_from(n).ok()) else {
            continue;
        };
        // Two of one number: which one the server would send is not known.
        if !indices.insert(index) {
            tracks.retain(|track| track.index != index);
            picture_tracks.retain(|track| track.index != index);
            continue;
        }
        let said = row["Title"].as_str();
        // Not an address and not the name of a file.
        let title = super::subtitles::shown_title(row).map(plain);
        let kind = kind_of(
            SubtitleKind {
                forced: row["IsForced"] == true,
                hearing_impaired: row["IsHearingImpaired"] == true,
            },
            said,
        );
        let code = row["Language"].as_str().unwrap_or("");
        let language = Language::of_code(code);
        let mut name = match (language, title) {
            (Some(language), Some(title)) if title.contains(language.name()) => title,
            (Some(language), Some(title)) => format!("{} · {title}", language.name()),
            (Some(language), None) => language.name().to_owned(),
            (None, Some(title)) => title,
            (None, None) => "Subtitles".to_owned(),
        };
        if kind.hearing_impaired && !kind_of(SubtitleKind::default(), Some(&name)).hearing_impaired
        {
            name.push_str(" · SDH");
        }
        if kind.forced && !kind_of(SubtitleKind::default(), Some(&name)).forced {
            name.push_str(" · Forced");
        }
        let names = if is_picture {
            &mut picture_names
        } else {
            &mut names
        };
        // The names of a group differ, or the player shows one of the tracks.
        let (base, mut count) = (name.clone(), 1);
        while !names.insert(name.clone()) {
            count += 1;
            name = format!("{base} {count}");
        }
        if is_picture {
            if picture_tracks.len() < MAX_TRACKS {
                picture_tracks.push(Pictures { index, name });
            }
        } else if tracks.len() < MAX_TRACKS {
            tracks.push(Track {
                index,
                name,
                language: language.map(|language| language.tag().to_owned()),
                kind,
            });
        }
    }
    (tracks, pictures, picture_tracks)
}

/// A title that fits into a quoted attribute and into a menu.
pub(super) fn plain(title: &str) -> String {
    let title: String = title
        .chars()
        .map(|c| match c {
            '"' => '\'',
            c if c.is_control() => ' ',
            c => c,
        })
        .take(80)
        .collect();
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn film(streams: Value) -> Subtitles {
        let source = json!({"RunTimeTicks": 1_250_000_000_u64, "MediaStreams": streams});
        Subtitles::of(&source, "edition", Clock::Film, false)
    }

    fn one(srt: &str) -> Subtitles {
        let film = film(json!([{"Type":"Subtitle","Index":3,"Codec":"subrip","Language":"heb"}]));
        film.wanted(uuid::Uuid::nil(), 0).unwrap();
        film.arrived(0, Ok(srt.as_bytes().to_vec()));
        film
    }

    /// The viewer comes back to a track some time after it failed.
    fn later(film: &Subtitles) {
        let mut loads = film.loads.lock().unwrap();
        assert!(matches!(loads.texts[0], Text::Failed(_)));
        loads.texts[0] = Text::Failed(Instant::now().checked_sub(REFUSED).unwrap());
    }

    fn part(film: &Subtitles, part: u32) -> String {
        film.part(0, part)
    }

    #[test]
    fn the_menu_has_the_text_tracks_of_the_film_and_counts_the_pictures() {
        let film = film(json!([
            {"Type":"Video","Index":0,"Codec":"hevc"},
            {"Type":"Subtitle","Index":2,"Codec":"subrip","Language":"rus","Title":"Forced","IsForced":false},
            {"Type":"Subtitle","Index":3,"Codec":"ass","Language":"rus","Title":"Full \"A\"\n"},
            {"Type":"Subtitle","Index":4,"Codec":"PGSSUB","Language":"eng"},
            {"Type":"Subtitle","Index":5,"Codec":"mov_text","Language":"iw"},
            {"Type":"Subtitle","Index":6,"Codec":"subrip","Language":"eng","IsHearingImpaired":true},
            {"Type":"Subtitle","Index":7,"Codec":"subrip","Language":"heb"},
            {"Type":"Subtitle","Index":8,"Codec":"subrip","Language":"\",URI=\"x"},
        ]));
        let media = film.media("/p");
        let lines: Vec<_> = media.lines().collect();
        let start = "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=";
        assert_eq!(
            lines[..4],
            [
                format!(
                    "{start}\"Russian · Forced\",DEFAULT=NO,AUTOSELECT=YES,FORCED=YES,LANGUAGE=\"ru\",URI=\"/p/subtitles-0.m3u8\""
                ),
                format!(
                    "{start}\"Russian · Full 'A'\",DEFAULT=NO,AUTOSELECT=YES,FORCED=NO,LANGUAGE=\"ru\",URI=\"/p/subtitles-1.m3u8\""
                ),
                format!(
                    "{start}\"Hebrew\",DEFAULT=NO,AUTOSELECT=YES,FORCED=NO,LANGUAGE=\"he\",URI=\"/p/subtitles-2.m3u8\""
                ),
                format!(
                    "{start}\"English · SDH\",DEFAULT=NO,AUTOSELECT=YES,FORCED=NO,LANGUAGE=\"en\",CHARACTERISTICS=\"public.accessibility.transcribes-spoken-dialog,public.accessibility.describes-music-and-sound\",URI=\"/p/subtitles-3.m3u8\""
                ),
            ]
        );
        assert!(lines[4].contains("NAME=\"Hebrew 2\""));
        assert!(lines[5].contains("NAME=\"Subtitles\"") && !lines[5].contains("LANGUAGE"));
        assert_eq!((film.report().tracks, film.report().pictures), (5, 1));
    }

    #[test]
    fn a_film_without_text_or_of_unknown_length_offers_nothing() {
        for streams in [
            Value::Null,
            json!([]),
            json!([{"Type":"Subtitle","Index":1,"Codec":"dvd_subtitle"}]),
            json!([{"Type":"Subtitle","Index":1,"Codec":"subrip"},{"Type":"Subtitle","Index":1,"Codec":"ass"}]),
        ] {
            assert!(film(streams).is_empty());
        }
        let source = json!({"MediaStreams":[{"Type":"Subtitle","Index":1,"Codec":"subrip"}]});
        assert!(Subtitles::of(&source, "edition", Clock::Film, false).is_empty());
    }

    #[test]
    fn the_parts_cover_the_film_and_a_line_across_two_is_in_both() {
        let film = one(
            "1\n00:00:01,500 --> 00:00:02,000\none\n\n2\n00:00:59,000 --> 00:01:01,000\n<i>two</i> & <b>three\n\n3\n00:02:04,000 --> 00:02:04,900\nlast\n",
        );
        let list = film.playlist("/p", 0);
        let lengths: Vec<_> = list.lines().filter(|l| l.starts_with("#EXTINF")).collect();
        assert_eq!(
            lengths,
            ["#EXTINF:60.000,", "#EXTINF:60.000,", "#EXTINF:5.000,"]
        );
        assert!(list.contains("/p/subtitles-0-2.vtt\n#EXT-X-ENDLIST"));
        assert_eq!(film.asked("subtitles-0.m3u8"), Some(Asked::Playlist(0)));
        assert_eq!(film.asked("subtitles-0-2.vtt"), Some(Asked::Part(0, 2)));
        for name in [
            "subtitles-1.m3u8",
            "subtitles-0-3.vtt",
            "subtitles-0-x.vtt",
            "master.m3u8",
        ] {
            assert_eq!(film.asked(name), None, "{name}");
        }
        let across = "00:00:59.000 --> 00:01:01.000\ntwo &amp; three\n\n";
        assert_eq!(
            part(&film, 0),
            format!(
                "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:0,LOCAL:00:00:00.000\n\n00:00:01.500 --> 00:00:02.000\none\n\n{across}"
            )
        );
        assert!(part(&film, 1).ends_with(&format!("\n\n{across}")));
        assert!(part(&film, 2).contains("last"));
    }

    /// Where in the film a player shows the first line of a part. It lays the text on the
    /// clock of the picture: a segment that begins at `film` seconds is stamped `film + ahead`.
    fn shown_at(part: &str, ahead: f64) -> f64 {
        let map = part.lines().nth(1).unwrap();
        let (ticks, local) = map
            .strip_prefix("X-TIMESTAMP-MAP=MPEGTS:")
            .unwrap()
            .split_once(',')
            .unwrap();
        assert_eq!(local, "LOCAL:00:00:00.000");
        let line = part.lines().find(|line| line.contains(" --> ")).unwrap();
        let clock = line.split(' ').next().unwrap();
        let start = clock
            .split(':')
            .fold(0.0, |sum, n| sum * 60.0 + n.parse::<f64>().unwrap());
        start + ticks.parse::<f64>().unwrap() / 90_000.0 - ahead
    }

    /// Jellyfin 12.4 stamps copied MP4 segments with the time in the film and MPEG-TS ones ten
    /// seconds later, at the start of a film as well as in the middle: 0 and 826.784 against
    /// 10 and 611.083 for a segment that the playlist puts at 601.083.
    #[test]
    fn a_line_is_shown_when_it_is_said_from_the_start_after_a_jump_and_opened_in_the_middle() {
        let streams = json!([{"Type":"Subtitle","Index":1,"Codec":"subrip"}]);
        let source = json!({"RunTimeTicks":72_000_000_000_u64,"MediaStreams":streams});
        let srt = "1\n00:00:05,250 --> 00:00:07,000\nfirst\n\n\
                   2\n00:20:03,500 --> 00:20:05,000\nafter a jump\n\n\
                   3\n01:30:30,125 --> 01:30:32,000\nlate\n";
        for (clock, ahead) in [(Clock::Film, 0.0), (Clock::TransportStream, 10.0)] {
            let film = Subtitles::of(&source, "edition", clock, false);
            film.arrived(0, Ok(srt.as_bytes().to_vec()));
            // The player asks for the part of the place where it is, and for no other.
            for said in [5430.125, 5.25, 1203.5] {
                let part = part(&film, (said / f64::from(PART)) as u32);
                let shown = shown_at(&part, ahead);
                assert!((shown - said).abs() < 0.001, "{clock:?} {said} {shown}");
            }
        }
    }

    #[test]
    fn hebrew_is_laid_out_from_the_right_also_after_a_latin_name() {
        let film = one(
            "1\n00:00:01,000 --> 00:00:02,000\nDavid, איפה היית?\nOK.\n\n2\n00:00:03,000 --> 00:00:04,000\nלא יודע.\n",
        );
        let text = part(&film, 0);
        assert!(
            text.contains("\n\u{200f}David, איפה היית?\nOK.\n"),
            "{text}"
        );
        let film = one(
            "1\n00:00:01,000 --> 00:00:02,000\n?איפה היית\n\n2\n00:00:03,000 --> 00:00:04,000\n.לא יודע\n",
        );
        assert!(part(&film, 0).contains("\n\u{200e}?איפה היית\n"));
    }

    #[test]
    fn a_hebrew_word_does_not_turn_an_english_line_around() {
        let film = one(
            "1\n00:00:01,000 --> 00:00:02,000\nThe word שלום means peace.\nשלום is a word.\nHe said:\nמה שלומך היום, Dan?\n& & לך\n",
        );
        let text = part(&film, 0);
        assert!(
            text.contains(
                "\n\u{200e}The word שלום means peace.\n\u{200e}שלום is a word.\nHe said:\n\u{200f}מה שלומך היום, Dan?\n\u{200f}&amp; &amp; לך\n"
            ),
            "{text}"
        );
        // A long name does not turn a Hebrew line around either.
        let film = one(
            "1\n00:00:01,000 --> 00:00:02,000\nChristopher, בוא!\nאני לא יודע איפה הוא.\nDavid.\n",
        );
        let text = part(&film, 0);
        assert!(
            text.contains("\n\u{200f}Christopher, בוא!\n\u{200f}אני לא יודע איפה הוא.\nDavid.\n"),
            "{text}"
        );
    }

    #[test]
    fn a_track_for_the_foreign_lines_is_offered_but_is_not_a_choice() {
        let film = film(json!([
            {"Type":"Subtitle","Index":2,"Codec":"subrip","Language":"eng","IsForced":true},
            {"Type":"Subtitle","Index":3,"Codec":"PGSSUB","Language":"eng"},
        ]));
        let media = film.media("/p");
        assert!(media.contains("FORCED=YES") && media.contains("NAME=\"English · Forced\""));
        let report = film.report();
        assert_eq!((report.tracks, report.forced, report.pictures), (0, 1, 1));
    }

    #[test]
    fn pictures_have_names_to_choose_from_and_only_they_can_be_drawn() {
        let source = json!({"RunTimeTicks": 1_250_000_000_u64, "MediaStreams": [
            {"Type":"Subtitle","Index":2,"Codec":"subrip","Language":"eng"},
            {"Type":"Subtitle","Index":5,"Codec":"PGSSUB","Language":"eng"},
            {"Type":"Subtitle","Index":6,"Codec":"PGSSUB","Language":"eng"},
            {"Type":"Subtitle","Index":7,"Codec":"PGSSUB","Language":"rus","Title":"Full"},
            {"Type":"Subtitle","Index":8,"Codec":"PGSSUB","Language":"heb"},
            {"Type":"Subtitle","Index":8,"Codec":"DVDSUB","Language":"fre"},
        ]});
        let report = Subtitles::of(&source, "edition", Clock::Film, false).report();
        assert_eq!((report.tracks, report.pictures), (1, 5));
        // The text track of the same language takes no name away from them.
        assert_eq!(
            json!(report)["pictureTracks"],
            json!([
                {"index":5,"name":"English"},
                {"index":6,"name":"English 2"},
                {"index":7,"name":"Russian · Full"},
            ])
        );
        for (wanted, drawn) in [
            (Some(5), Some(5)),
            (Some(2), None),
            (Some(8), None),
            (Some(9), None),
            (None, None),
        ] {
            assert_eq!(drawable(&source, wanted), drawn, "{wanted:?}");
        }
        // No text goes over a film that has one drawn into it.
        let drawn = Subtitles::of(&source, "edition", Clock::Film, true);
        assert!(drawn.is_empty() && drawn.media("/p").is_empty());
        assert_eq!(drawn.report().picture_tracks.len(), 3);
    }

    #[test]
    fn a_gateway_that_gives_up_first_does_not_lose_the_text() {
        let patience = Patience {
            held: Duration::from_millis(20),
            pause: Duration::ZERO,
            total: Duration::from_secs(60),
        };
        let asked = std::cell::Cell::new(0);
        // `slow` requests are held and then refused, as by a gateway. The next one has the answer.
        let read = |slow: u32, then: fn() -> Result<Vec<u8>, Failure>| {
            asked.set(0);
            let text = patience.read(
                || {
                    asked.set(asked.get() + 1);
                    if asked.get() <= slow {
                        std::thread::sleep(patience.held);
                        return Err(Failure::Unavailable);
                    }
                    then()
                },
                || asked.get() < 5,
            );
            (text.ok(), asked.get())
        };
        assert_eq!(
            read(2, || Ok(b"text".to_vec())),
            (Some(b"text".to_vec()), 3)
        );
        assert_eq!(
            read(0, || Err(Failure::Denied)),
            (None, 1),
            "a refusal is told"
        );
        assert_eq!(read(1, || Err(Failure::Denied)), (None, 2));
        assert_eq!(
            read(99, || Ok(Vec::new())),
            (None, 5),
            "the film was closed"
        );
        let over = Patience {
            total: Duration::ZERO,
            ..patience
        };
        let once = over.read(
            || {
                std::thread::sleep(over.held);
                Err(Failure::Unavailable)
            },
            || true,
        );
        assert!(once.is_err(), "not for ever");
    }

    #[test]
    fn a_text_that_is_late_or_refused_is_told_and_asked_for_again() {
        let film = film(json!([{"Type":"Subtitle","Index":3,"Codec":"subrip"}]));
        let id = uuid::Uuid::nil();
        assert_eq!(
            film.wanted(id, 0).as_deref(),
            Some("/Videos/00000000000000000000000000000000/edition/Subtitles/3/0/Stream.srt")
        );
        assert!(film.report().loading);
        assert_eq!(film.wanted(id, 0), None, "one request is enough");
        let empty = part(&film, 0);
        assert!(empty.starts_with("WEBVTT") && !empty.contains("-->"));
        film.arrived(0, Ok(b"<html>no</html>".to_vec()));
        assert!(film.report().failed && !film.report().loading);
        assert_eq!(film.wanted(id, 0), None, "not once for each part");
        film.ask_again();
        assert!(!film.report().failed);
        assert!(film.wanted(id, 0).is_some(), "the viewer does not wait");
        film.ask_again();
        assert_eq!(film.wanted(id, 0), None, "one request is enough");
        film.arrived(0, Err(Failure::Unavailable));
        assert_eq!(film.wanted(id, 0), None, "the parts wait again");
        later(&film);
        assert!(film.wanted(id, 0).is_some());
        film.arrived(0, Err(Failure::Unavailable));
        assert_eq!(film.report().late, 0, "nothing to read again");
        later(&film);
        assert!(film.wanted(id, 0).is_some());
        film.arrived(0, Ok(b"1\n00:00:01,000 --> 00:00:02,000\nhere\n".to_vec()));
        assert!(part(&film, 0).contains("here"));
        assert!(!film.report().failed && !film.report().loading && !film.report().silent);
        assert_eq!(film.report().late, 1, "the player still has the empty part");
        // Nobody speaks in it. That is no failure.
        let silent = one("\n");
        assert!(part(&silent, 0).starts_with("WEBVTT"));
        assert_eq!(silent.report().late, 0, "nobody was answered without it");
        assert!(silent.report().silent && !silent.report().failed);
    }
}
