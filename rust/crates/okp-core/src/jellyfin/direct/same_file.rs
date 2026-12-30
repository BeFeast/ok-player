//! Which video file a place belongs to, when other things at the server change (#1787).
//!
//! A place used to be kept under the [`revision`] of its file. That one also says whether the
//! title has other files, and names every stream, those in files beside the video too. A second
//! version, or a subtitle file that came or went, made another one of it, and the place was lost.
//!
//! The name of a place is now made of the video file alone. The server makes the `ETag` of a file
//! from the time it was changed, so a file that was replaced has another name. A place that has
//! its former name is still found, and gets the new one when it is written again.
//!
//! The server has one place for a title, whatever version it was watched in. So the name also says
//! whether the file was the only one: only then the place of the server was one in this file.
use super::options::revision;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cell::OnceCell;
use std::collections::HashMap;

/// These are written where the revision was, for older versions refuse a document with a field they
/// do not know. They read this one, and find no place under it.
const ALONE: &str = "file:";
const AMONG_OTHERS: &str = "files:";

/// With more files of subtitles and sound beside the video, a former name is looked for only among
/// those that have all of them. Six make 64 selections, each with and without another version.
const MOST_BESIDE: usize = 6;

#[derive(Clone)]
pub(in crate::jellyfin) struct SameFile {
    multiple: bool,
    named: Named,
    /// Who opens the file has made sure that a place with this name is one in it.
    also: Option<String>,
}

#[derive(Clone)]
enum Named {
    ByFile {
        digest: String,
        source: Value,
        /// The names of before, and whether the file was the only one then. They are made only
        /// when a place has a name of that kind.
        former: OnceCell<HashMap<String, bool>>,
    },
    /// The server does not say enough to tell two files apart. Only the same revision does.
    ByRevision(String),
}

impl SameFile {
    pub(in crate::jellyfin) fn of(source: &Value, multiple: bool) -> Self {
        let etag = source["ETag"].as_str().filter(|tag| !tag.is_empty());
        let number = |key: &str| source[key].as_u64().filter(|n| *n > 0);
        let named = match (etag, number("Size"), number("RunTimeTicks")) {
            (Some(etag), Some(size), Some(ticks)) => {
                use base64::Engine;
                let file = json!([source["Id"], etag, size, ticks]);
                let digest = Sha256::digest(file.to_string());
                Named::ByFile {
                    digest: base64::engine::general_purpose::STANDARD.encode(digest),
                    source: source.clone(),
                    former: OnceCell::new(),
                }
            }
            _ => Named::ByRevision(revision(source, multiple)),
        };
        Self {
            multiple,
            named,
            also: None,
        }
    }

    /// The name that a place in this file is written under.
    pub(in crate::jellyfin) fn name(&self) -> String {
        match &self.named {
            Named::ByFile { digest, .. } if self.multiple => format!("{AMONG_OTHERS}{digest}"),
            Named::ByFile { digest, .. } => format!("{ALONE}{digest}"),
            Named::ByRevision(revision) => revision.clone(),
        }
    }

    /// Whether an older version than this one gave the name. It can be of any file then.
    pub(in crate::jellyfin) fn is_former(name: &str) -> bool {
        Self::key(name) == name
    }

    /// What two names of one file have in common.
    pub(in crate::jellyfin) fn key(name: &str) -> &str {
        let digest = name.strip_prefix(ALONE);
        digest
            .or_else(|| name.strip_prefix(AMONG_OTHERS))
            .unwrap_or(name)
    }

    /// Whether a place with this name is one in this file. `Some(true)`: the title had no other
    /// file then, so the place of the server was one in this file too.
    fn place(&self, name: &str) -> Option<bool> {
        let given = self.also.as_deref() == Some(name);
        let known = match &self.named {
            Named::ByRevision(revision) => (revision == name).then_some(!self.multiple),
            Named::ByFile {
                digest,
                source,
                former,
            } => {
                if let Some(alone) = name.strip_prefix(ALONE) {
                    (alone == digest).then_some(true)
                } else if let Some(among) = name.strip_prefix(AMONG_OTHERS) {
                    (among == digest).then_some(false)
                } else {
                    former
                        .get_or_init(|| former_names(source))
                        .get(name)
                        .copied()
                }
            }
        };
        known.or(given.then_some(false))
    }

    pub(in crate::jellyfin) fn has(&self, name: &str) -> bool {
        self.place(name).is_some()
    }

    /// The last place kept in the title has this name. Whether the one that the server has for the
    /// title is one in this file, too: with other files it can be that of another one.
    pub(in crate::jellyfin) fn is_the_title(&self, name: &str) -> bool {
        !self.multiple && self.place(name) == Some(true)
    }

    /// The last place kept in the title has this name, and the title had other files then.
    pub(in crate::jellyfin) fn was_among_others(&self, name: &str) -> bool {
        name.starts_with(AMONG_OTHERS) || self.place(name) == Some(false)
    }

    pub(in crate::jellyfin) fn also(&mut self, name: String) {
        self.also = Some(name);
    }
}

/// The revisions this file had when some of the files beside it were not there yet. One that has
/// gone since cannot be guessed.
fn former_names(source: &Value) -> HashMap<String, bool> {
    let none = Vec::new();
    let streams = source["MediaStreams"].as_array().unwrap_or(&none);
    let beside: Vec<_> = streams
        .iter()
        .enumerate()
        .filter_map(|(at, stream)| (stream["IsExternal"] == true).then_some(at))
        .collect();
    let selections = if beside.len() <= MOST_BESIDE {
        1_usize << beside.len()
    } else {
        1
    };
    let mut names = HashMap::new();
    for missing in 0..selections {
        let gone: Vec<_> = beside
            .iter()
            .enumerate()
            .filter_map(|(bit, at)| (missing >> bit & 1 == 1).then_some(*at))
            .collect();
        let mut then = source.clone();
        if !gone.is_empty() {
            // The server numbers the streams of a title without a gap.
            let numbers: Vec<_> = gone
                .iter()
                .filter_map(|at| streams[*at]["Index"].as_i64())
                .collect();
            let left = streams
                .iter()
                .enumerate()
                .filter(|(at, _)| !gone.contains(at));
            then["MediaStreams"] = left
                .map(|(_, stream)| {
                    let mut stream = stream.clone();
                    if let Some(index) = stream["Index"].as_i64() {
                        let before = numbers.iter().filter(|gone| **gone < index).count();
                        stream["Index"] = (index - before as i64).into();
                    }
                    stream
                })
                .collect();
        }
        names.extend([false, true].map(|multiple| (revision(&then, multiple), !multiple)));
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn film(streams: Value) -> Value {
        json!({"Id":"film","ETag":"one","Size":7,"RunTimeTicks":9,"MediaStreams":streams})
    }

    fn stream(index: u32, kind: &str, beside: bool) -> Value {
        json!({"Index":index,"Type":kind,"IsExternal":beside,"Path":kind})
    }

    /// Servers of version 10.11 and 12 number the files beside the video first, and others last.
    #[test]
    fn a_former_name_is_found_wherever_the_files_beside_are_numbered() {
        let before = film(json!([
            stream(0, "Video", false),
            stream(1, "Audio", false)
        ]));
        let first = film(json!([
            stream(0, "Subtitle", true),
            stream(1, "Video", false),
            stream(2, "Audio", false)
        ]));
        let last = film(json!([
            stream(0, "Video", false),
            stream(1, "Audio", false),
            stream(2, "Subtitle", true)
        ]));
        for now in [&before, &first, &last] {
            for multiple in [false, true] {
                let file = SameFile::of(now, multiple);
                assert!(file.has(&revision(&before, false)));
                assert!(file.has(&revision(&before, true)));
                assert_eq!(file.is_the_title(&revision(&before, false)), !multiple);
                assert!(!file.is_the_title(&revision(&before, true)));
            }
        }
        let mut other = before.clone();
        other["ETag"] = "two".into();
        assert!(!SameFile::of(&other, false).has(&revision(&before, false)));
    }

    #[test]
    fn a_server_that_does_not_say_enough_is_compared_as_before() {
        let whole = film(json!([stream(0, "Video", false)]));
        for (key, nothing) in [
            ("ETag", json!("")),
            ("ETag", Value::Null),
            ("Size", json!(0)),
            ("Size", Value::Null),
            ("RunTimeTicks", json!(0)),
            ("RunTimeTicks", Value::Null),
        ] {
            let mut source = whole.clone();
            source[key] = nothing;
            let file = SameFile::of(&source, false);
            assert_eq!(file.name(), revision(&source, false), "{key}");
            assert!(file.is_the_title(&file.name()));
            assert!(!file.has(&revision(&source, true)), "{key}");
            assert!(!file.has(&SameFile::of(&whole, false).name()), "{key}");
        }
    }
}
