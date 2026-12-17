//! A small, curated reference edit. Resolve intervals without network or disk
//! access on playback ticks. A provider ID or duration alone is never a match.
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

#[derive(Deserialize)]
struct Sheet {
    schema: u8,
    length: u64,
    sample: String,
    events: Vec<Event>,
}
#[derive(Deserialize)]
struct Event {
    start: f64,
    end: f64,
    kind: String,
    text: String,
    source: Option<String>,
}
fn parse(bytes: &[u8]) -> Option<Sheet> {
    let sheet: Sheet = serde_json::from_slice(bytes).ok()?;
    (sheet.schema == 1
        && sheet.length >= 3 * BLOCK
        && sheet.events.len() <= 512
        && sheet.events.iter().all(|e| {
            e.start >= 0.
                && e.start < e.end
                && !e.text.trim().is_empty()
                && (e.kind == "visible"
                    || (matches!(e.kind.as_str(), "music" | "fact")
                        && e.source.as_ref().is_some_and(|v| !v.trim().is_empty())))
        }))
    .then_some(sheet)
}
static SHEET: LazyLock<Option<Sheet>> = LazyLock::new(|| parse(include_bytes!("scenes.json")));
const BLOCK: u64 = 65536;

pub(super) fn matches(length: u64, mut read: impl FnMut(u64, u64) -> Option<Vec<u8>>) -> bool {
    let Some(sheet) = SHEET.as_ref().filter(|s| s.length == length) else {
        return false;
    };
    let mut hash = Sha256::new();
    for offset in [0, length / 2, length - BLOCK] {
        let Some(chunk) = read(offset, BLOCK).filter(|c| c.len() == BLOCK as usize) else {
            return false;
        };
        hash.update(chunk);
    }
    use std::fmt::Write;
    let mut digest = String::new();
    for byte in hash.finalize() {
        let _ = write!(digest, "{byte:02x}");
    }
    digest == sheet.sample
}

/// Optional local verification of the reference edit on a background worker.
pub fn local_scene_movie(path: &str) -> Option<Value> {
    use std::io::{Read, Seek, SeekFrom};
    let path = std::path::Path::new(path);
    let meta = path.metadata().ok()?;
    if !meta.is_file() || meta.len() != SHEET.as_ref()?.length {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    if !matches(meta.len(), |offset, len| {
        let mut bytes = vec![0; len as usize];
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }) {
        return None;
    }
    Some(
        json!({"title":"Tears of Steel","cast":[{"name":"Vanja Rukavina","role":"Thom"},{"name":"Denise Rebergen","role":"Celia"}],
        "chapters":[],"otherMovies":[],"verifiedScenes":true,"local":true}),
    )
}

/// Only call for a movie whose reference fingerprint was verified.
pub fn scene_at(seconds: f64, original_audio: bool) -> Option<Value> {
    if !seconds.is_finite() {
        return None;
    }
    let mut visible = Vec::new();
    let mut music = None;
    let mut fact = None;
    let mut source = None;
    for e in &SHEET.as_ref()?.events {
        if !(e.start..e.end).contains(&seconds) {
            continue;
        }
        match e.kind.as_str() {
            "visible" => visible.push(&e.text),
            "music" if original_audio => music = Some(&e.text),
            "fact" => {
                fact = Some(&e.text);
                source = e.source.as_ref();
            }
            _ => {}
        }
    }
    if visible.is_empty() && music.is_none() && fact.is_none() {
        return None;
    }
    Some(json!({"visible":visible,"music":music,"fact":fact,"source":source}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seeks_gaps_music_and_spoilers() {
        assert!(scene_at(24.999, true).is_none());
        assert_eq!(
            scene_at(25., true).unwrap()["visible"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(scene_at(35., true).is_none());
        assert!(scene_at(608., true).is_none());
        assert!(scene_at(603., false).is_none());
        let credits = scene_at(606., true).unwrap();
        assert_eq!(credits["visible"], json!([]));
        assert!(credits["music"].is_string() && credits["fact"].is_string());
        assert!(scene_at(31., true).unwrap()["fact"].is_string());
        assert!(scene_at(30.999, true).unwrap()["fact"].is_null());
        assert!(scene_at(f64::NAN, true).is_none());
    }
    #[test]
    fn other_edits_and_invalid_sheets_fail_closed() {
        assert!(!matches(42, |_, _| panic!("unrelated file read")));
        assert!(!matches(372178639, |_, n| Some(vec![0; n as usize])));
        assert!(!matches(372178639, |_, _| None));
        let mut sheet: Value = serde_json::from_slice(include_bytes!("scenes.json")).unwrap();
        sheet["events"][0]["end"] = json!(1);
        assert!(parse(sheet.to_string().as_bytes()).is_none());
    }
    #[test]
    fn reference_when_provided() {
        if let Ok(path) = std::env::var("OKP_SCENE_REFERENCE") {
            assert_eq!(local_scene_movie(&path).unwrap()["verifiedScenes"], true);
        }
    }
}
