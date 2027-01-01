//! External audio is offered from PlaybackInfo, but no audio request is made
//! until the listener chooses it. Keep the authenticated byte reader scoped to
//! the live video. Neither a URL nor a filesystem path from the server is used.
use super::super::server::Failure;
use super::{
    BLOCK, DirectStream, Grant, MediaRoute, Original, PREFIX, PlaybackReader, Server,
    content_range, strong_etag, valid_body_length,
};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use uuid::Uuid;

#[derive(Clone)]
pub struct AudioChoice {
    pub id: i64,
    pub language: String,
    pub title: String,
    pub uri: String,
    pub(super) index: u32,
}

// mpv assigns positive C int IDs. An offer has a distinct, per-playback
// Int64 ID until mpv opens it and supplies a real track ID.
const FIRST_ID: i64 = 1 << 32;
static NEXT: AtomicI64 = AtomicI64::new(FIRST_ID);

pub fn is_sidecar_choice(id: i64) -> bool {
    id >= FIRST_ID
}

pub(super) fn choices(streams: &Value) -> Vec<AudioChoice> {
    let Some(rows) = streams.as_array() else {
        return Vec::new();
    };
    let mut counts = HashMap::new();
    for index in rows.iter().filter_map(|s| s["Index"].as_u64()) {
        *counts.entry(index).or_insert(0) += 1;
    }
    rows.iter()
        .filter_map(|row| {
            let index = row["Index"].as_u64()?;
            if counts.get(&index) != Some(&1)
                || index > i32::MAX as u64
                || row["Type"] != "Audio"
                || row["IsExternal"] != true
            {
                return None;
            }
            let codec = row["Codec"].as_str().unwrap_or_default();
            let ext = row["Path"]
                .as_str()
                .and_then(|s| s.rsplit_once('.'))
                .map(|(_, e)| e);
            if !["aac", "m4a", "mp4a"]
                .iter()
                .any(|c| codec.eq_ignore_ascii_case(c))
                || ext.is_some_and(|e| !e.eq_ignore_ascii_case("m4a"))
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
            let title = crate::track_label::language_name(&language)
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    if language == "und" {
                        "External audio".to_owned()
                    } else {
                        language.to_ascii_uppercase()
                    }
                });
            Some(AudioChoice {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                language,
                title,
                uri: format!("{PREFIX}{}/audio.m4a", Uuid::new_v4().simple()),
                index: index as u32,
            })
        })
        .take(32)
        .collect()
}

pub(super) struct Source {
    server: Weak<Server>,
    item: Uuid,
    version: Uuid,
    tracks: Vec<AudioChoice>,
}
type Sources = HashMap<String, Arc<Source>>;
fn sources() -> MutexGuard<'static, Sources> {
    static SOURCES: LazyLock<Mutex<Sources>> = LazyLock::new(Mutex::default);
    SOURCES.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct Lease {
    location: String,
    source: Arc<Source>,
}
impl Lease {
    pub(super) fn register(
        location: &str,
        original: &Original,
        tracks: Vec<AudioChoice>,
    ) -> Option<Self> {
        if tracks.is_empty() {
            return None;
        }
        let version = Uuid::parse_str(&original.version).ok()?;
        let source = Arc::new(Source {
            server: original.server.clone(),
            item: original.item,
            version,
            tracks,
        });
        sources().insert(location.into(), source.clone());
        Some(Self {
            location: location.into(),
            source,
        })
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        // The row can be open again already.
        let mut sources = sources();
        let own = |it: &Arc<Source>| Arc::ptr_eq(it, &self.source);
        if sources.get(&self.location).is_some_and(own) {
            sources.remove(&self.location);
        }
    }
}
/// Menu lookup only. No HTTP request, file lookup or player callback.
pub fn audio_choices(location: &str) -> Vec<AudioChoice> {
    if !location.starts_with(PREFIX) {
        return Vec::new();
    }
    sources()
        .get(location)
        .filter(|s| s.server.upgrade().is_some_and(|p| !p.stopped()))
        .map(|s| s.tracks.clone())
        .unwrap_or_default()
}

#[derive(Clone)]
pub(super) struct AudioRange {
    parent: Weak<Source>,
    pub(super) index: u32,
}
impl AudioRange {
    pub(super) fn active(&self) -> bool {
        self.parent.strong_count() != 0
    }
}

pub(in crate::jellyfin) fn open(uri: &str) -> Result<DirectStream, Failure> {
    let (parent, index) = sources()
        .values()
        .find_map(|p| {
            p.tracks
                .iter()
                .find(|t| t.uri == uri)
                .map(|t| (Arc::downgrade(p), t.index))
        })
        .ok_or(Failure::Expired)?;
    let (item, version, server) = {
        let source = parent.upgrade().ok_or(Failure::Expired)?;
        (
            source.item,
            source.version.simple().to_string(),
            source.server.clone(),
        )
    };
    let audio = AudioRange { parent, index };
    let account = server.upgrade().ok_or(Failure::Expired)?;
    let reply = account.media_range(
        item,
        &version,
        MediaRoute::Sidecar(index),
        0,
        BLOCK - 1,
        None,
    )?;
    let (span, length) = content_range(&reply)?;
    if !(8..=1 << 30).contains(&length) {
        return Err(Failure::InvalidRange);
    }
    // The total in Content-Range determines whether the server may clip the
    // requested range at EOF. Any other change to its bounds is invalid.
    let end = length.min(BLOCK);
    if span != format!("bytes 0-{}", end - 1) || !valid_body_length(&reply, end) {
        return Err(Failure::InvalidRange);
    }
    let validator = reply
        .headers()
        .get("ETag")
        .filter(|tag| strong_etag(tag))
        .ok_or(Failure::InvalidReply)?
        .clone();
    if !audio.active() || account.stopped() {
        return Err(Failure::Expired);
    }
    Ok(DirectStream {
        reader: PlaybackReader {
            next: Some(0),
            body: Some((end, reply.into_body().into_reader())),
        },
        ..DirectStream::audio_only(Original {
            server,
            item,
            version,
            length,
            validator: Some(validator),
            embedded_audio: false,
            item_chapters: false,
            grant: Grant::Sidecar(audio),
        })
    })
}
