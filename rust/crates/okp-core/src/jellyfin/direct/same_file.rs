//! Which video file a place belongs to, when other things at the server change (#1787).
//!
//! A place used to be kept under the [`revision`] of its file. That one also says whether the
//! title has other files, and names every stream, those in files beside the video too. A second
//! version, or a subtitle file that came or went, made another one of it, and the place was lost.
//!
//! The name of a place is now made of the video file alone. The server makes the `ETag` of a file
//! from the time it was changed, so a file that was replaced has another name. A place that has
//! its former name is still found, and gets the new one when it is written again.
use super::options::revision;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

/// It is written where the revision was, for older versions refuse a document with a field they do
/// not know. They read this one, and find no place under it.
const PREFIX: &str = "file:";

/// With more files of subtitles and sound beside the video, a former name is looked for only among
/// those that have all of them. Six make 64 selections, each with and without another version.
const MOST_BESIDE: usize = 6;

#[derive(Clone)]
pub(in crate::jellyfin) struct SameFile {
    name: String,
    former: HashSet<String>,
}

impl SameFile {
    pub(in crate::jellyfin) fn of(source: &Value, multiple: bool) -> Self {
        // Nothing tells two files apart when the server says neither. Only the same revision does.
        let etag = source["ETag"].as_str().filter(|tag| !tag.is_empty());
        let size = source["Size"].as_u64().filter(|size| *size > 0);
        let (Some(etag), Some(size)) = (etag, size) else {
            return Self {
                name: revision(source, multiple),
                former: HashSet::new(),
            };
        };
        use base64::Engine;
        let file = json!([source["Id"], etag, size, source["RunTimeTicks"]]);
        let digest = Sha256::digest(file.to_string());
        let name = base64::engine::general_purpose::STANDARD.encode(digest);
        Self {
            name: format!("{PREFIX}{name}"),
            former: former(source),
        }
    }

    /// The name that a place in this file is written under.
    pub(in crate::jellyfin) fn name(&self) -> &str {
        &self.name
    }

    /// Whether a place with this name is one in this file.
    pub(in crate::jellyfin) fn has(&self, name: &str) -> bool {
        self.name == name || self.former.contains(name)
    }

    /// Who opens the file has made sure that a place with this name is one in it.
    pub(in crate::jellyfin) fn also(&mut self, name: String) {
        if !self.name.starts_with(PREFIX) {
            self.name.clone_from(&name);
        }
        self.former.insert(name);
    }
}

/// The revisions this file had when some of the files beside it were not there yet. One that has
/// gone since cannot be guessed.
fn former(source: &Value) -> HashSet<String> {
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
    let mut names = HashSet::new();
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
        names.extend([false, true].map(|multiple| revision(&then, multiple)));
    }
    names
}
