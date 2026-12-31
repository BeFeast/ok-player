//! The subtitles that YouTube has for a video: which there are, and the text of the one that the viewer
//! chooses.
//!
//! The list comes with the answer that opens the video, so it costs no request. It is kept in memory
//! only, like everything else about a page. YouTube's own translations are left out: they are neither
//! what was written for the video nor what is said in it.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use crate::jellyfin::SubtitleFile;
use crate::track_label::language_name;
use crate::youtube_access::youtube_video_id;

const MAX_VIDEOS: usize = 64;
const MAX_CAPTIONS: usize = 200;
const MAX_TEXT: u64 = 8 << 20;
const PATIENCE: Duration = Duration::from_secs(10);
const ADDRESS: &str = "https://www.youtube.com/api/timedtext?";

pub(crate) const FILE_PREFIX: &str = ".okp-youtube-subtitle-";
const AUTOMATIC: &str = "auto";

/// The titles of the tracks in the engine. The labels know them by these.
pub const TITLE: &str = "YouTube";
pub const AUTOMATIC_TITLE: &str = "YouTube, automatic";

/// Subtitles that YouTube offers for a video.
#[derive(Clone, PartialEq, Eq)]
pub struct Caption {
    /// As YouTube has it, such as `pt-BR`, but `he` for Hebrew, which it calls `iw`.
    pub language: String,
    /// Recognized by YouTube from the sound, and not written by anybody.
    pub automatic: bool,
    url: String,
}

/// The address is signed for this computer and names the video.
impl std::fmt::Debug for Caption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Caption")
            .field("language", &self.language)
            .field("automatic", &self.automatic)
            .finish_non_exhaustive()
    }
}

impl Caption {
    fn new(language: &str, automatic: bool, url: &str) -> Option<Self> {
        let is_tag = |tag: &str| {
            (2..=20).contains(&tag.len())
                && tag
                    .bytes()
                    .all(|it| it.is_ascii_alphanumeric() || it == b'-')
        };
        let (_, query) = split(url)?;
        let translated = query.split('&').any(|it| it.starts_with("tlang="));
        if translated || !is_tag(language) {
            return None;
        }
        Some(Self {
            language: match language {
                "iw" => "he".to_owned(),
                other => other.to_owned(),
            },
            automatic,
            url: url.to_owned(),
        })
    }

    /// The row of the menu, the same before and after the text is there.
    #[must_use]
    pub fn label(&self) -> String {
        label(&self.language, self.title())
    }

    /// The title of its track in the engine.
    #[must_use]
    pub fn title(&self) -> &'static str {
        if self.automatic {
            AUTOMATIC_TITLE
        } else {
            TITLE
        }
    }

    /// The same one, whatever its address is by now.
    #[must_use]
    pub fn is(&self, other: &Self) -> bool {
        (&self.language, self.automatic) == (&other.language, other.automatic)
    }
}

/// The address up to the query, and the query. None when it is not one of YouTube.
fn split(url: &str) -> Option<(&str, &str)> {
    let (place, query) = url.split_at(url.find('?')? + 1);
    (place == ADDRESS || is_fixture(place)).then_some((place, query))
}

/// The tests have a host of their own, on this computer.
#[cfg(any(test, feature = "loopback-fixtures"))]
fn is_fixture(place: &str) -> bool {
    place.starts_with("http://127.0.0.1:")
}

#[cfg(not(any(test, feature = "loopback-fixtures")))]
fn is_fixture(_: &str) -> bool {
    false
}

/// `language` is a tag as in [`Caption::language`].
pub(crate) fn label(language: &str, title: &str) -> String {
    let (code, region) = language.split_once('-').unwrap_or((language, ""));
    let name = language_name(code).map_or_else(|| code.to_ascii_uppercase(), str::to_owned);
    let region = match region {
        "" => String::new(),
        region => format!(" ({region})"),
    };
    format!("{name}{region} · {title}")
}

/// The title and the language of the track, when the file at `path` is one of these.
#[must_use]
pub fn named(path: &Path) -> Option<(&'static str, String)> {
    let name = path.file_name()?.to_str()?;
    let name = name.strip_prefix(FILE_PREFIX)?.strip_suffix(".srt")?;
    let (_, tags) = name.split_once('.')?;
    Some(match tags.split_once('.') {
        Some((AUTOMATIC, language)) => (AUTOMATIC_TITLE, language.to_owned()),
        _ => (TITLE, tags.to_owned()),
    })
}

/// What YouTube's player answer names. None when it says nothing of subtitles at all, which can also
/// mean that it keeps quiet about them.
fn of_player_reply(reply: &Value) -> Option<Vec<Caption>> {
    let tracks = reply.pointer("/captions/playerCaptionsTracklistRenderer/captionTracks")?;
    let tracks = tracks.as_array()?.iter().filter_map(|track| {
        let text = |name: &str| track.get(name).and_then(Value::as_str);
        Caption::new(
            text("languageCode")?,
            text("kind") == Some("asr"),
            text("baseUrl")?,
        )
    });
    Some(in_order(tracks.collect()))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct OfExtractor {
    subtitles: Option<BTreeMap<String, Vec<Format>>>,
    automatic_captions: Option<BTreeMap<String, Vec<Format>>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Format {
    url: Option<String>,
}

/// The same from what yt-dlp says of a page. Among its automatic ones are all the translations.
fn of_extractor(raw: &str) -> Option<Vec<Caption>> {
    let page = serde_json::from_str::<OfExtractor>(raw).ok()?;
    let of = |all: Option<BTreeMap<String, Vec<Format>>>, automatic: bool| {
        all.into_iter()
            .flatten()
            .filter_map(move |(tag, formats)| {
                let language = tag.strip_suffix("-orig").unwrap_or(&tag);
                let mut urls = formats.iter().filter_map(|it| it.url.as_deref());
                urls.find_map(|url| Caption::new(language, automatic, url))
            })
            .collect::<Vec<_>>()
    };
    if page.subtitles.is_none() && page.automatic_captions.is_none() {
        return None;
    }
    let mut all = of(page.subtitles, false);
    all.extend(of(page.automatic_captions, true));
    Some(in_order(all))
}

/// Those that somebody wrote come first, each language once.
fn in_order(captions: Vec<Caption>) -> Vec<Caption> {
    let mut all: Vec<Caption> = Vec::new();
    for automatic in [false, true] {
        for caption in captions.iter().filter(|it| it.automatic == automatic) {
            if all.len() < MAX_CAPTIONS && !all.iter().any(|it| it.is(caption)) {
                all.push(caption.clone());
            }
        }
    }
    all
}

type Videos = VecDeque<(String, Vec<Caption>)>;

/// The video used last is at the back.
static VIDEOS: LazyLock<Mutex<Videos>> = LazyLock::new(Mutex::default);

fn remember(url: &str, captions: Option<Vec<Caption>>) {
    let (Some(id), Some(captions)) = (youtube_video_id(url), captions) else {
        return;
    };
    let mut videos = VIDEOS.lock().unwrap_or_else(PoisonError::into_inner);
    // One client can say that there are none where another one has named them.
    if captions.is_empty()
        && videos
            .iter()
            .any(|(video, known)| *video == id && !known.is_empty())
    {
        return;
    }
    videos.retain(|(video, _)| *video != id);
    videos.push_back((id, captions));
    while videos.len() > MAX_VIDEOS {
        videos.pop_front();
    }
}

/// The player answered for the page `url`.
pub(crate) fn remember_player_reply(url: &str, reply: &Value) {
    remember(url, of_player_reply(reply));
}

/// yt-dlp answered for the page `url`. The answer is long, and the video must not wait for this.
pub(crate) fn remember_extractor(url: &str, raw: &str) {
    if youtube_video_id(url).is_none() {
        return;
    }
    let (url, raw) = (url.to_owned(), raw.to_owned());
    let _ = std::thread::Builder::new()
        .name("okp-youtube-captions".to_owned())
        .spawn(move || remember(&url, of_extractor(&raw)));
}

/// What there is for the page `url`. None when nobody has asked, and an empty list when there is
/// nothing.
#[must_use]
pub fn known(url: &str) -> Option<Vec<Caption>> {
    let id = youtube_video_id(url)?;
    let videos = VIDEOS.lock().unwrap_or_else(PoisonError::into_inner);
    let found = videos.iter().find(|(video, _)| *video == id);
    found.map(|(_, captions)| captions.clone())
}

/// Ask YouTube as a guest what there is for the page `url`, as when it opens. For a video that plays
/// from a copy. Blocks for the network.
pub fn look_up(url: &str) {
    let control = crate::url_resolver::ResolveControl::new();
    let _ = crate::youtube_direct::GuestPlayer::default().resolve_ephemeral(
        url,
        &control,
        &std::sync::atomic::AtomicBool::new(false),
    );
}

/// For the tests of the crates above, which have no server.
#[cfg(any(test, feature = "loopback-fixtures"))]
#[doc(hidden)]
pub fn remember_for_tests(url: &str, captions: &[(&str, bool, &str)]) {
    let captions = captions.iter();
    let captions =
        captions.map(|(language, automatic, url)| Caption::new(language, *automatic, url));
    remember(url, captions.collect::<Option<Vec<_>>>().map(in_order));
}

#[cfg(any(test, feature = "loopback-fixtures"))]
#[doc(hidden)]
#[must_use]
pub fn file_for_tests(caption: &Caption, text: &str) -> CaptionFile {
    write(caption, text).expect("the file is written")
}

/// The text of a caption in a file that only this user can read. It is deleted with this.
#[derive(Debug)]
pub struct CaptionFile(SubtitleFile);

impl CaptionFile {
    #[must_use]
    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

/// Read `caption` of the page `url` into a file. The address of a list that is some hours old does not
/// hold any more, so that is asked for once more. Blocks for the network. In a `private` session it
/// shares no connection with what is read outside of it.
pub fn read(url: &str, caption: &Caption, private: bool) -> Result<CaptionFile, &'static str> {
    read_with(url, caption, private, look_up)
}

fn read_with(
    url: &str,
    caption: &Caption,
    private: bool,
    look_up: impl FnOnce(&str),
) -> Result<CaptionFile, &'static str> {
    const REFUSED: &str = "YouTube did not give these subtitles. Try again later.";
    let agent = if private {
        crate::youtube_stream::private_stream_agent()
    } else {
        crate::youtube_stream::shared_http_agent()
    };
    let text = fetch(&agent, caption).or_else(|| {
        look_up(url);
        fetch(&agent, known(url)?.iter().find(|it| it.is(caption))?)
    });
    write(caption, &text.ok_or(REFUSED)?).ok_or("The subtitles could not be stored.")
}

fn fetch(agent: &ureq::Agent, caption: &Caption) -> Option<String> {
    let (place, query) = split(&caption.url)?;
    let mut url = place.to_owned();
    for part in query.split('&').filter(|it| !it.starts_with("fmt=")) {
        url.push_str(part);
        url.push('&');
    }
    url.push_str("fmt=srt");
    let answer = agent
        .get(&url)
        .config()
        .timeout_global(Some(PATIENCE))
        .build()
        .call()
        .ok()
        .filter(|answer| answer.status().is_success())?;
    let mut text = String::new();
    let mut body = answer.into_body().into_reader().take(MAX_TEXT);
    body.read_to_string(&mut text).ok()?;
    // Without the right token YouTube answers with nothing, and calls that a success.
    lines_of(&text, caption.automatic)
}

fn write(caption: &Caption, text: &str) -> Option<CaptionFile> {
    let language = &caption.language;
    let tags = match caption.automatic {
        true => format!("{AUTOMATIC}.{language}"),
        false => language.clone(),
    };
    let path: PathBuf = SubtitleFile::place(FILE_PREFIX, &tags, "srt");
    SubtitleFile::write(&path, text).ok().map(CaptionFile)
}

/// The lines of a text, or None when there is none.
///
/// Those that YouTube recognized stay on until long after the next one has begun, and would be on
/// the screen two or three at once. Each of them ends now when the next begins. Where somebody wrote
/// the text, lines that are on together are meant to be.
fn lines_of(srt: &str, automatic: bool) -> Option<String> {
    let srt = srt.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut lines: Vec<(u64, u64, String)> = Vec::new();
    for block in srt.split("\n\n") {
        let mut rows = block.trim_matches('\n').lines();
        let Some((from, to)) = rows.find_map(times) else {
            continue;
        };
        let text = rows.collect::<Vec<_>>().join("\n");
        if to > from && !text.trim().is_empty() {
            lines.push((from, to, text));
        }
    }
    lines.sort_by_key(|(from, ..)| *from);
    let mut out = String::with_capacity(srt.len());
    for (index, (from, to, text)) in lines.iter().enumerate() {
        // Two that begin together are meant to be there together.
        let mut later = lines[index + 1..].iter().map(|(next, ..)| *next);
        let to = later
            .find(|next| automatic && next > from)
            .map_or(*to, |next| next.min(*to));
        let (from, to) = (stamp(*from), stamp(to));
        write!(out, "{}\n{from} --> {to}\n{text}\n\n", index + 1).ok()?;
    }
    (!out.is_empty()).then_some(out)
}

fn times(row: &str) -> Option<(u64, u64)> {
    let (from, to) = row.split_once("-->")?;
    Some((millis(from.trim())?, millis(to.trim())?))
}

fn millis(stamp: &str) -> Option<u64> {
    let (clock, millis) = stamp.split_once([',', '.'])?;
    let mut seconds = 0;
    for part in clock.split(':') {
        seconds = seconds * 60 + part.parse::<u64>().ok()?;
    }
    Some(seconds * 1000 + millis.parse::<u64>().ok()?)
}

fn stamp(millis: u64) -> String {
    let seconds = millis / 1000;
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    format!(
        "{hours:02}:{minutes:02}:{:02},{:03}",
        seconds % 60,
        millis % 1000
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn address(of: &str) -> String {
        format!("{ADDRESS}v=cap00000001&{of}")
    }

    fn shown(captions: &[Caption]) -> Vec<String> {
        captions.iter().map(Caption::label).collect()
    }

    #[test]
    fn written_ones_come_first_and_automatic_ones_say_so() {
        let track = |language: &str, kind: Option<&str>, url: String| json!({"languageCode": language, "kind": kind, "baseUrl": url});
        let reply = json!({"captions": {"playerCaptionsTracklistRenderer": {"captionTracks": [
            track("ru", Some("asr"), address("lang=ru&kind=asr")),
            track("iw", None, address("lang=iw")),
            track("ru", None, address("lang=ru")),
            track("pt-BR", None, address("lang=pt-BR")),
            track("nl", None, address("lang=nl")),
            // A translation, another server, and no language at all.
            track("en", None, address("lang=ru&tlang=en")),
            track("fr", None, "https://example.org/api/timedtext?lang=fr".into()),
            track("../x", None, address("lang=x")),
        ]}}});
        let captions = of_player_reply(&reply).unwrap();
        assert_eq!(
            shown(&captions),
            [
                "עברית · YouTube",
                "Русский · YouTube",
                "PT (BR) · YouTube",
                "NL · YouTube",
                "Русский · YouTube, automatic"
            ]
        );
        assert!(!format!("{captions:?}").contains("cap00000001"));

        let url = "https://www.youtube.com/watch?v=cap00000001";
        assert_eq!(known(url), None);
        remember_player_reply(url, &reply);
        assert_eq!(known("https://youtu.be/cap00000001"), Some(captions));
        // Another client keeps quiet about them, and what is known stays.
        remember_player_reply(url, &json!({"videoDetails": {}}));
        assert_eq!(known(url).unwrap().len(), 5);
        remember(
            url,
            of_extractor(r#"{"subtitles":{},"automatic_captions":{}}"#),
        );
        assert_eq!(known(url).unwrap().len(), 5, "nor does one that has none");
        assert_eq!(known("https://example.org/cap00000001"), None);
    }

    #[test]
    fn the_extractor_names_the_same_without_its_translations() {
        let format = |url: String| json!([{"ext": "json3", "url": url}, {"ext": "vtt"}]);
        let raw = json!({
            "title": "Harbour",
            "subtitles": {"he": format(address("lang=iw")), "live_chat": [{"url": "https://www.youtube.com/watch"}]},
            "automatic_captions": {
                "ru-orig": format(address("lang=ru&kind=asr")),
                "ru": format(address("lang=ru&kind=asr")),
                "en": format(address("lang=ru&kind=asr&tlang=en")),
            },
        });
        let captions = of_extractor(&raw.to_string()).unwrap();
        assert_eq!(
            shown(&captions),
            ["עברית · YouTube", "Русский · YouTube, automatic"]
        );
        assert!(of_extractor(r#"{"title":"Harbour"}"#).is_none());
        assert!(of_extractor(r#"{"subtitles":{}}"#).unwrap().is_empty());
    }

    #[test]
    fn a_file_tells_its_language_and_who_wrote_it() {
        for (language, automatic, title) in [
            ("ru", false, TITLE),
            ("pt-BR", true, AUTOMATIC_TITLE),
            ("iw", false, TITLE),
        ] {
            let caption = Caption::new(language, automatic, &address("lang=x")).unwrap();
            let file = write(&caption, "1\n").unwrap();
            let named = named(file.path()).unwrap();
            assert_eq!(named, (title, caption.language.clone()));
            assert_eq!(label(&named.1, named.0), caption.label());
            let path = file.path().to_owned();
            assert!(path.exists());
            drop(file);
            assert!(!path.exists());
        }
        assert_eq!(named(Path::new("/films/Harbour.ru.srt")), None);
    }

    const OVERLAP: &str =
        "1\n00:00:01,000 --> 00:00:10,000\nsign\n\n2\n00:00:03,000 --> 00:00:04,000\nline\n\n";

    fn text_of(file: &CaptionFile) -> String {
        std::fs::read_to_string(file.path()).unwrap()
    }

    #[test]
    fn a_text_that_somebody_wrote_keeps_the_lines_that_are_on_together() {
        let host = okp_test_fixtures::TextHost::start(|_| (200, OVERLAP.to_owned()));
        for private in [false, true] {
            for (automatic, end) in [(false, "00:00:10,000"), (true, "00:00:03,000")] {
                let url = host.address("lang=en&fmt=json3&v=x");
                let caption = Caption::new("en", automatic, &url).unwrap();
                let file = read_with("", &caption, private, |_| unreachable!()).unwrap();
                let first = format!("1\n00:00:01,000 --> {end}\nsign\n");
                assert!(text_of(&file).starts_with(&first), "{}", text_of(&file));
            }
        }
        // Whatever the list named, the text is asked for in the format that is read here.
        let asked = host.asked();
        assert_eq!(asked.len(), 4);
        for asked in asked {
            assert!(asked.ends_with("?lang=en&v=x&fmt=srt"), "{asked}");
        }
    }

    #[test]
    fn an_address_that_does_not_hold_any_more_is_asked_for_once_more() {
        let page = "https://www.youtube.com/watch?v=cap00000002";
        // YouTube refuses it, or answers with nothing and calls that a success.
        for (status, body) in [(404, OVERLAP), (200, "")] {
            let host = okp_test_fixtures::TextHost::start(move |asked| {
                if asked.contains("at=new") {
                    (200, OVERLAP.to_owned())
                } else {
                    (status, body.to_owned())
                }
            });
            let [old, new] = ["at=old", "at=new"].map(|at| host.address(at));
            remember_for_tests(page, &[("en", false, &old)]);
            let caption = known(page).unwrap().remove(0);
            let refused = read_with(page, &caption, false, |_| {}).unwrap_err();
            assert_eq!(
                refused,
                "YouTube did not give these subtitles. Try again later."
            );
            let file = read_with(page, &caption, false, |asked| {
                assert_eq!(asked, page);
                remember_for_tests(page, &[("en", false, &new)]);
            });
            assert!(text_of(&file.unwrap()).contains("sign"));
        }
    }

    #[test]
    fn a_line_ends_when_the_next_one_begins() {
        let srt = "1\n00:00:01,000 --> 00:00:06,000\nпервая\n\n2\n00:00:03,500 --> 00:00:08,000\nвторая\nстрока\n\n\
            3\n00:00:09,000 --> 00:00:10,000\nleft\n\n4\n00:00:09,000 --> 00:00:10,000\nright\n\n\
            5\n01:00:00,000 --> 01:00:01,250\n\n\n6\nbroken\n";
        assert_eq!(
            lines_of(srt, true).unwrap(),
            "1\n00:00:01,000 --> 00:00:03,500\nпервая\n\n2\n00:00:03,500 --> 00:00:08,000\nвторая\nстрока\n\n\
             3\n00:00:09,000 --> 00:00:10,000\nleft\n\n4\n00:00:09,000 --> 00:00:10,000\nright\n\n"
        );
        for nothing in ["", "\n\n", "<html>no</html>"] {
            assert_eq!(lines_of(nothing, true), None);
            assert_eq!(lines_of(nothing, false), None);
        }
    }
}
