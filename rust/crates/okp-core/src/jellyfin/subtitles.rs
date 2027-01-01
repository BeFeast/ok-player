//! Read-only access to the text subtitles beside the open Direct Play edition.
//! The server turns WebVTT and ASS into SRT when it is asked for that.
//! PlaybackInfo supplies stream indices. Never follow a Path or DeliveryUrl.

use super::{Failure, Server};
use crate::subtitle_kind::{SubtitleKind, kind_of};
use crate::subtitle_sidecars::Language;
use crate::track_label::{self, ServerSubtitleRow};
use crate::{srt, subtitle_format};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use uuid::Uuid;

#[derive(Serialize)]
pub(super) struct Track {
    pub(super) index: i32,
    pub(super) language: String,
    /// What the viewer reads for it in every list.
    pub(super) name: String,
    #[serde(skip_serializing_if = "is_false")]
    forced: bool,
    #[serde(rename = "hearingImpaired", skip_serializing_if = "is_false")]
    hearing_impaired: bool,
    /// The file has a layout of its own, which an ASS reader can keep.
    #[serde(skip)]
    styled: bool,
}

/// A subtitle inside the file of the film.
pub(super) struct Inside {
    language: Option<String>,
    /// What the page of the film says for it, with the format.
    label: String,
}

/// The subtitles of one edition.
#[derive(Default)]
pub(super) struct Listed {
    /// The files that the server can give.
    pub(super) beside: Vec<Track>,
    /// In the order of the file, as libmpv counts them.
    pub(super) inside: Vec<Inside>,
}

impl Listed {
    pub(super) fn of(streams: &Value) -> Self {
        Self {
            beside: tracks(streams),
            inside: inside(streams),
        }
    }
}

/// The names Jellyfin has for the text files that it can give as SRT.
fn is_plain_text(codec: &str) -> bool {
    ["subrip", "srt", "webvtt", "vtt"]
        .iter()
        .any(|known| codec.eq_ignore_ascii_case(known))
}

fn is_styled(codec: &str) -> bool {
    codec.eq_ignore_ascii_case("ass") || codec.eq_ignore_ascii_case("ssa")
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde asks for a reference
fn is_false(flag: &bool) -> bool {
    !flag
}

/// What the viewer chose on the page of the film, before it was opened. The
/// player has it from the first moment and needs to know whose choice it is.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Chosen {
    Off {},
    /// The number of an embedded track, as libmpv counts them.
    Track {
        id: i64,
    },
    /// A track of the server, under the name the player has its file by.
    File {
        path: String,
        index: i32,
        language: String,
        #[serde(skip)]
        name: String,
    },
    /// A track of the server that could not be read before the film opened. It may
    /// still come with the others.
    Missing {
        index: i32,
        language: String,
    },
}

/// The code of the language. Anything else that the server says there is not for the viewer.
fn language(row: &Value) -> Option<&str> {
    let code = row["Language"].as_str()?;
    let is_code = (2..=3).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphabetic());
    is_code.then_some(code)
}

/// The title that the server has for a track, if it can be shown. It takes some from the name of a
/// file, and that is not for the viewer to read.
pub(super) fn shown_title(row: &Value) -> Option<&str> {
    let title = row["Title"].as_str()?.trim();
    let lower = title.to_lowercase();
    let path = row["Path"].as_str().unwrap_or_default().to_lowercase();
    let file = path.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let is_file = [
        "srt", "ass", "ssa", "vtt", "sub", "sup", "idx", "mkv", "mp4",
    ]
    .iter()
    .any(|kind| lower.ends_with(&format!(".{kind}")));
    let is_shown = !title.is_empty()
        && title.chars().count() <= 60
        && !title.contains(['/', '\\'])
        && !title.chars().any(char::is_control)
        && !is_file
        && lower != file
        && lower != stem;
    is_shown.then_some(title)
}

/// What the viewer reads for each subtitle of the film, inside it or beside it, by its number. With
/// the format where it says something of the look.
pub(super) fn names(streams: &Value) -> HashMap<i32, (String, Option<&'static str>)> {
    let rows: Vec<_> = streams
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["Type"] == "Subtitle")
        .filter_map(|row| {
            let codec = row["Codec"].as_str();
            let format = match codec {
                Some(codec) if is_styled(codec) => Some("ASS"),
                codec => subtitle_format::image_format_name(codec),
            };
            let flags = SubtitleKind {
                forced: row["IsForced"] == true,
                hearing_impaired: row["IsHearingImpaired"] == true,
            };
            Some(ServerSubtitleRow {
                index: i32::try_from(row["Index"].as_u64()?).ok()?,
                language: language(row),
                kind: kind_of(flags, shown_title(row)),
                format,
                title: shown_title(row),
                external: row["IsExternal"] == true,
            })
        })
        .collect();
    let names = track_label::server_subtitle_names(&rows);
    let named = rows.iter().zip(names);
    named
        .map(|(row, name)| (row.index, (name, row.format)))
        .collect()
}

/// A name as the lists show it.
pub(super) fn label((name, format): &(String, Option<&'static str>)) -> String {
    format.map_or_else(|| name.clone(), |format| format!("{name} · {format}"))
}

fn inside(streams: &Value) -> Vec<Inside> {
    let names = names(streams);
    let rows = streams.as_array().into_iter().flatten();
    let mut inside: Vec<_> = rows
        .filter(|row| row["Type"] == "Subtitle" && row["IsExternal"] != true)
        .filter_map(|row| {
            let index = i32::try_from(row["Index"].as_u64()?).ok()?;
            let inside = Inside {
                language: language(row).map(str::to_owned),
                label: label(names.get(&index)?),
            };
            Some((index, inside))
        })
        .collect();
    inside.sort_by_key(|(index, _)| *index);
    inside.into_iter().map(|(_, inside)| inside).collect()
}

/// What the page of the film in `location` says for the subtitles inside it, by the number that
/// libmpv has for them (#1881). `tracks` are all those that the engine found inside, with their
/// languages. Empty for any other film, and when the server does not describe the same tracks: a
/// wrong name is worse than the one that the file gives.
#[must_use]
pub fn inside_subtitle_labels(
    location: &str,
    tracks: &[(i64, Option<&str>)],
) -> HashMap<i64, String> {
    let Some(source) = current(location) else {
        return HashMap::new();
    };
    let inside = &source.listed.inside;
    let mut tracks = tracks.to_vec();
    tracks.sort_unstable_by_key(|(id, _)| *id);
    let known = |code: Option<&str>| code.and_then(Language::of_code).map(Language::name);
    let same = tracks.len() == inside.len()
        && tracks.iter().zip(inside).zip(1..).all(|((track, it), id)| {
            let (engine, server) = (known(track.1), known(it.language.as_deref()));
            track.0 == id && (engine.is_none() || server.is_none() || engine == server)
        });
    if !same {
        return HashMap::new();
    }
    let labels = inside.iter().map(|it| it.label.clone());
    tracks.iter().map(|(id, _)| *id).zip(labels).collect()
}

pub(super) fn tracks(streams: &Value) -> Vec<Track> {
    let names = names(streams);
    let Some(streams) = streams.as_array() else {
        return vec![];
    };
    let index = |row: &Value| i32::try_from(row["Index"].as_u64()?).ok();
    // An ambiguous index might resolve to a different format or an embedded stream.
    let mut counts = HashMap::<i32, usize>::new();
    for row in streams.iter().filter(|s| s["Type"] == "Subtitle") {
        if let Some(i) = index(row) {
            *counts.entry(i).or_default() += 1;
        }
    }
    streams
        .iter()
        .filter_map(|row| {
            let index = index(row)?;
            let codec = row["Codec"].as_str()?;
            if row["Type"] != "Subtitle"
                || row["IsExternal"] != true
                || row["IsTextSubtitleStream"] == false
                || !(is_plain_text(codec) || is_styled(codec))
                || counts.get(&index) != Some(&1)
            {
                return None;
            }
            let language = language(row).unwrap_or("und").to_ascii_lowercase();
            Some(Track {
                index,
                language,
                name: names.get(&index).map(|it| it.0.clone())?,
                forced: row["IsForced"] == true,
                hearing_impaired: row["IsHearingImpaired"] == true,
                styled: is_styled(codec),
            })
        })
        .take(128)
        .collect()
}

struct Source {
    server: Weak<Server>,
    item: Uuid,
    version: String,
    main_length: Option<u64>,
    listed: Listed,
    chosen: Option<Chosen>,
}

// Saved playlist rows keep their route on repeat. The new decoder can
// open it before the old one closes, or a speculative open can be dropped.
type Sources = HashMap<String, Vec<Arc<Source>>>;

fn sources() -> MutexGuard<'static, Sources> {
    static SOURCES: LazyLock<Mutex<Sources>> = LazyLock::new(Mutex::default);
    SOURCES.lock().unwrap_or_else(PoisonError::into_inner)
}

fn current(location: &str) -> Option<Arc<Source>> {
    sources().get(location)?.last().cloned()
}

fn is_current(location: &str, source: &Arc<Source>) -> bool {
    current(location).is_some_and(|active| Arc::ptr_eq(&active, source))
}

pub(super) struct SubtitleLease {
    location: String,
    source: Arc<Source>,
}

impl SubtitleLease {
    pub(super) fn register(
        location: &str,
        server: Weak<Server>,
        item: Uuid,
        version: &str,
        main_length: Option<u64>,
        listed: Listed,
        chosen: Option<Chosen>,
    ) -> Self {
        let source = Arc::new(Source {
            server,
            item,
            version: version.to_owned(),
            main_length,
            listed,
            chosen,
        });
        sources()
            .entry(location.to_owned())
            .or_default()
            .push(source.clone());
        Self {
            location: location.to_owned(),
            source,
        }
    }
}

impl Drop for SubtitleLease {
    fn drop(&mut self) {
        let mut active = sources();
        if let Some(readers) = active.get_mut(&self.location) {
            readers.retain(|reader| !Arc::ptr_eq(reader, &self.source));
            if readers.is_empty() {
                active.remove(&self.location);
            }
        }
    }
}

pub(super) fn subtitle_source(location: &str) -> Option<(Arc<Server>, Uuid)> {
    let source = current(location)?;
    let server = source.server.upgrade().filter(|s| !s.stopped())?;
    Some((server, source.item))
}

/// Local capability check only. Access rights are verified immediately before
/// requesting audio from the server. Download rights cover the main cut only.
pub fn has_subtitle_audio(location: &str) -> bool {
    current(location).is_some_and(|source| {
        source.main_length.is_some() && source.server.upgrade().is_some_and(|s| !s.stopped())
    })
}

pub(super) fn open_audio(
    location: &str,
    start_ticks: u64,
) -> Result<ureq::BodyReader<'static>, &'static str> {
    const CLOSED: &str = "Playback changed. Reopen Get Subtitles.";
    let source = current(location).ok_or(CLOSED)?;
    let server = source
        .server
        .upgrade()
        .filter(|s| !s.stopped())
        .ok_or(CLOSED)?;
    let length = source
        .main_length
        .ok_or("Choose the main edition to generate subtitles.")?;
    super::direct::check_download(&server, source.item, length)?;
    if server.stopped() || !is_current(location, &source) {
        return Err(CLOSED);
    }
    server
        .audio_stream(source.item, &source.version, start_ticks)
        .map_err(|failure| match failure {
            Failure::InvalidReply | Failure::Unavailable => {
                "Jellyfin could not transcode this audio. Check audio transcoding on the server."
            }
            _ => failure.message(),
        })
}

pub(super) const PAGE_FILE: &str = ".okp-jellyfin-";

/// A subtitle chosen on the page of a film opens with the film, and libmpv names it after its
/// file. So the name of that file says whose it is.
pub(super) fn page_file(language: &str, format: &str) -> Option<String> {
    let path = super::subtitle_loader::SubtitleFile::place(PAGE_FILE, language, format);
    Some(path.to_str()?.to_owned())
}

/// The language of such a file; None for any other.
#[must_use]
pub fn page_subtitle_language(path: &str) -> Option<&str> {
    let name = std::path::Path::new(path).file_name()?.to_str()?;
    let stem = name.strip_prefix(PAGE_FILE)?;
    let (_, language) = stem
        .strip_suffix(".srt")
        .or_else(|| stem.strip_suffix(".ass"))?
        .rsplit_once('.')?;
    Some(language)
}

/// The title for the engine of a subtitle that opened with its film from the page of it.
#[must_use]
pub fn page_subtitle_title(path: &str) -> String {
    let sources = sources();
    let mut open = sources.values().flatten();
    let name = open.find_map(|source| match &source.chosen {
        Some(Chosen::File { path: it, name, .. }) if it == path => Some(name.as_str()),
        _ => None,
    });
    super::subtitle_loader::server_subtitle_title(name)
}

/// None lists tracks without I/O. Only a viewer-selected Jellyfin stream index
/// makes a request. A late response cannot outlive its reader or sign-in.
pub fn subtitles(location: &str, index: Option<i32>) -> Option<Value> {
    answer(location, index, None)
}

/// The same for an engine that draws ASS: such a file comes as it was written, under `ass`. When
/// that cannot be read, its text still comes as SRT.
#[must_use]
pub fn subtitle_as_written(location: &str, index: Option<i32>) -> Option<Value> {
    subtitle_as_written_while(location, index, &|| true)
}

/// The same, for a reader that can be stopped: the server is asked for the text only when it still
/// `goes_on`.
pub(super) fn subtitle_as_written_while(
    location: &str,
    index: Option<i32>,
    goes_on: &dyn Fn() -> bool,
) -> Option<Value> {
    answer(location, index, Some(goes_on))
}

impl Track {
    /// Both path components were validated when preparing Direct Play.
    pub(super) fn read(
        &self,
        server: &Server,
        item: Uuid,
        version: &str,
        as_written: Option<&dyn Fn() -> bool>,
    ) -> Result<(&'static str, String), Failure> {
        let fetch = |format: &str| {
            let path = format!(
                "/Videos/{}/{version}/Subtitles/{}/0/Stream.{format}",
                item.simple(),
                self.index
            );
            String::from_utf8(server.get_bytes(&path, &[])?).map_err(|_| Failure::InvalidReply)
        };
        if self.styled
            && let Some(goes_on) = as_written
        {
            match fetch("ass") {
                Ok(text) if valid_ass(&text) => return Ok(("ass", text)),
                Err(error @ (Failure::Expired | Failure::Denied | Failure::AccountClosed)) => {
                    return Err(error);
                }
                _ if !goes_on() => return Err(Failure::Unavailable),
                _ => {}
            }
        }
        let text = fetch("srt")?;
        if !valid_srt(&text) {
            return Err(Failure::InvalidReply);
        }
        Ok(("srt", srt::without_reversed_cues(&text).into_owned()))
    }
}

fn answer(
    location: &str,
    index: Option<i32>,
    as_written: Option<&dyn Fn() -> bool>,
) -> Option<Value> {
    let source = current(location)?;
    let server = source.server.upgrade().filter(|s| !s.stopped())?;
    let reply = if let Some(index) = index {
        let track = source
            .listed
            .beside
            .iter()
            .find(|track| track.index == index)?;
        let still_reading = || as_written.is_some_and(|go| go()) && is_current(location, &source);
        let styled = as_written.map(|_| &still_reading as &dyn Fn() -> bool);
        match track.read(&server, source.item, &source.version, styled) {
            Ok((format, text)) => json!({(format):text}),
            Err(Failure::Expired | Failure::Denied) => {
                let mut active = sources();
                if let Some(readers) = active.get_mut(location) {
                    // Invalidate this reader and its predecessors. A newer
                    // open has already obtained its own playback grant.
                    if let Some(i) = readers.iter().position(|r| Arc::ptr_eq(r, &source)) {
                        readers.drain(..=i);
                    }
                    if readers.is_empty() {
                        active.remove(location);
                    }
                }
                return None;
            }
            Err(_) => return None,
        }
    } else {
        // The film and the edition by names of their own, the same however it was opened.
        let mut reply = json!({
            "tracks": source.listed.beside,
            "item": source.item.simple().to_string(),
            "edition": super::viewing::digest(&format!("edition\0{}", source.version)),
        });
        if let Some(chosen) = &source.chosen {
            reply["chosen"] = json!(chosen);
        }
        reply
    };
    (!server.stopped() && is_current(location, &source)).then_some(reply)
}

/// An ASS or SSA script with at least one line to show. An error page is no such file.
fn valid_ass(text: &str) -> bool {
    let mut lines = text.trim_start_matches('\u{feff}').lines().map(str::trim);
    !text.contains('\0')
        && lines
            .find(|line| !line.is_empty() && !line.starts_with(';'))
            .is_some_and(|line| line.starts_with('['))
        && lines.any(|line| line.starts_with("Dialogue:"))
}

/// The server's file has to begin like SubRip and to have a cue that can be
/// shown; a cue that cannot costs only itself. libmpv leaves out an empty one,
/// and [`srt::without_reversed_cues`] one that ends before it begins.
/// An error page is no such file.
pub(super) fn valid_srt(text: &str) -> bool {
    if text.contains('\0') {
        return false;
    }
    let mut lines = text
        .trim_start_matches('\u{feff}')
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let first = lines.next().unwrap_or_default();
    let timing = if first.parse::<u32>().is_ok() {
        lines.next().unwrap_or_default()
    } else {
        first
    };
    timing.len() <= 128
        && timing.starts_with(|c: char| c.is_ascii_digit())
        && timing.contains("-->")
        && srt::parse(Some(text)).iter().any(srt::SrtCue::has_time)
}
