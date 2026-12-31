//! The independent album decoder has no reusable addresses. Only scoped item IDs
//! cross a privacy switch. The library must list them again and issue fresh grants.
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::Path;

const FILE: &str = "album-resume.json";
const LIMIT: usize = 2 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Album {
    profile: String,
    path: Vec<String>,
    songs: Vec<String>,
    index: usize,
    position: f64,
    parked: bool,
    #[serde(rename = "canReturn")]
    can_return: bool,
}

impl Album {
    fn valid(&self) -> bool {
        self.profile.len() == 64
            && self.profile.bytes().all(|b| b.is_ascii_hexdigit())
            && (1..=128).contains(&self.path.len())
            && self.index < self.songs.len()
            && self.position.is_finite()
            && self.position >= 0.0
            && self
                .path
                .iter()
                .chain(&self.songs)
                .all(|id| matches!(id.len(), 32 | 36) && uuid::Uuid::parse_str(id).is_ok())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", tag = "op", deny_unknown_fields)]
enum Request {
    Park {
        album: Album,
    },
    Read {
        profile: String,
    },
    Resolve {
        profile: String,
        available: Vec<bool>,
    },
    Forget,
}

#[derive(Serialize)]
struct RestoredQueue {
    slots: Vec<usize>,
    index: Option<usize>,
}

#[derive(Default)]
pub struct AlbumHandoff {
    held: Option<Album>,
}

impl AlbumHandoff {
    pub fn clear(&mut self, directory: &Path) {
        self.held = None;
        let _ = fs::remove_file(directory.join(FILE));
    }

    /// The session supplies privacy and resume settings under its lock. A guest
    /// cannot read, replace or consume the album of the public session.
    pub fn exchange(
        &mut self,
        directory: &Path,
        private: bool,
        resume: bool,
        bytes: &[u8],
    ) -> Option<String> {
        if private || bytes.len() > LIMIT {
            return None;
        }
        let path = directory.join(FILE);
        match serde_json::from_slice(bytes).ok()? {
            Request::Park { album } => {
                if !album.valid() {
                    return None;
                }
                self.held = Some(album);
                if !resume {
                    let _ = fs::remove_file(path);
                    return Some("false".into());
                }
                let stored = serde_json::to_vec(&self.held).ok()?;
                fs::create_dir_all(directory).ok()?;
                let mut file = tempfile::NamedTempFile::new_in(directory).ok()?;
                file.write_all(&stored).ok()?;
                file.as_file().sync_all().ok()?;
                file.persist(path).ok()?;
                Some("true".into())
            }
            Request::Read { profile } => {
                if resume && self.held.is_none() {
                    let meta = path.symlink_metadata().ok()?;
                    if !meta.is_file() || meta.len() > LIMIT as u64 {
                        return None;
                    }
                    let album: Album = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
                    if !album.valid() {
                        return None;
                    }
                    self.held = Some(album);
                }
                let album = self.held.as_ref().filter(|it| it.profile == profile)?;
                serde_json::to_string(album).ok()
            }
            Request::Resolve { profile, available } => {
                // Keep the original handoff intact until the fresh stream grant arrives.
                let album = self.held.as_ref().filter(|it| it.profile == profile)?;
                if available.len() != album.songs.len() {
                    return None;
                }
                let slots: Vec<_> = available
                    .into_iter()
                    .enumerate()
                    .filter_map(|(slot, present)| present.then_some(slot))
                    .collect();
                let index = slots.iter().position(|&slot| slot == album.index);
                serde_json::to_string(&RestoredQueue { slots, index }).ok()
            }
            Request::Forget => {
                self.clear(directory);
                Some("true".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn resolve(available: [bool; 3]) -> Value {
        let dir = tempfile::tempdir().unwrap();
        let mut handoff = AlbumHandoff::default();
        let profile = "a".repeat(64);
        let album = json!({
            "profile": profile, "path": ["1".repeat(32)],
            "songs": ["4".repeat(32), "5".repeat(32), "3".repeat(32)],
            "index": 1, "position": 17.25, "parked": false, "canReturn": true
        });
        let mut exchange = |request: Value| {
            let reply = handoff
                .exchange(dir.path(), false, true, request.to_string().as_bytes())
                .unwrap();
            serde_json::from_str::<Value>(&reply).unwrap()
        };
        assert_eq!(exchange(json!({"op":"park", "album":album})), json!(true));
        let result = exchange(json!({"op":"resolve", "profile":profile, "available":available}));
        assert_eq!(exchange(json!({"op":"read", "profile":profile})), album);
        result
    }

    #[test]
    fn missing_predecessor_shifts_selection_in_saved_order() {
        assert_eq!(
            resolve([false, true, true]),
            json!({"slots":[1,2], "index":0})
        );
    }

    #[test]
    fn missing_selection_does_not_select_its_successor() {
        assert_eq!(
            resolve([true, false, true]),
            json!({"slots":[0,2], "index":null})
        );
    }
}
