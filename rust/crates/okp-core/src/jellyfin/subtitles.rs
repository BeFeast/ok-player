//! Read-only access to SRT sidecars of the open Direct Play edition.
//! PlaybackInfo supplies stream indices. Never follow a Path or DeliveryUrl.

use super::{Failure, Server};
use crate::srt;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use uuid::Uuid;

#[derive(Serialize)]
pub(super) struct Track {
    pub(super) index: i32,
    pub(super) language: String,
    #[serde(skip_serializing_if = "is_false")]
    forced: bool,
    #[serde(rename = "hearingImpaired", skip_serializing_if = "is_false")]
    hearing_impaired: bool,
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
    },
}

pub(super) fn tracks(streams: &Value) -> Vec<Track> {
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
                || !(codec.eq_ignore_ascii_case("subrip") || codec.eq_ignore_ascii_case("srt"))
                || counts.get(&index) != Some(&1)
            {
                return None;
            }
            let language = row["Language"]
                .as_str()
                .filter(|s| {
                    (2..=3).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphabetic())
                })
                .unwrap_or("und")
                .to_ascii_lowercase();
            Some(Track {
                index,
                language,
                forced: row["IsForced"] == true,
                hearing_impaired: row["IsHearingImpaired"] == true,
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
    tracks: Vec<Track>,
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
        tracks: Vec<Track>,
        chosen: Option<Chosen>,
    ) -> Self {
        let source = Arc::new(Source {
            server,
            item,
            version: version.to_owned(),
            main_length,
            tracks,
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

/// None lists tracks without I/O. Only a viewer-selected Jellyfin stream index
/// makes a request. A late response cannot outlive its reader or sign-in.
pub fn subtitles(location: &str, index: Option<i32>) -> Option<Value> {
    let source = current(location)?;
    let server = source.server.upgrade().filter(|s| !s.stopped())?;
    let reply = if let Some(index) = index {
        if !source.tracks.iter().any(|track| track.index == index) {
            return None;
        }
        // Both path components were validated when preparing Direct Play.
        let path = format!(
            "/Videos/{}/{}/Subtitles/{index}/0/Stream.srt",
            source.item.simple(),
            source.version
        );
        let bytes = match server.get_bytes(&path, &[]) {
            Ok(bytes) => bytes,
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
        };
        let text = std::str::from_utf8(&bytes).ok()?;
        if !valid_srt(text) {
            return None;
        }
        json!({"srt":text})
    } else {
        // The film and the edition by names of their own, the same however it was opened.
        let mut reply = json!({
            "tracks": source.tracks,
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

// The shared parser tolerates arbitrary preambles and skips malformed blocks.
// Require a SubRip header per cue before passing remote text on to a decoder.
pub(super) fn valid_srt(text: &str) -> bool {
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return false;
    }
    // Match the shared parser's treatment of whitespace-only separators.
    // Preserve the server text including formatting in the actual reply.
    let text = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut normalized = String::with_capacity(text.len());
    for line in text.lines() {
        normalized.push_str(line.trim_end_matches([' ', '\t']));
        normalized.push('\n');
    }
    let mut count = 0;
    for block in normalized
        .split("\n\n")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if block.len() > 16_384 {
            return false;
        }
        let mut lines = block.lines();
        let first = lines.next().unwrap_or_default();
        let timing = if first.trim().parse::<u32>().is_ok() {
            lines.next().unwrap_or_default().trim()
        } else {
            first
        };
        if timing.len() > 128
            || !timing.starts_with(|c: char| c.is_ascii_digit())
            || !timing.contains("-->")
        {
            return false;
        }
        count += 1;
    }
    let cues = srt::parse(Some(&normalized));
    count > 0 && cues.len() == count && cues.iter().all(|cue| cue.end_seconds > cue.start_seconds)
}
