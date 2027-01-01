//! No title, artwork, file path, URL, opaque handoff or credential belongs
//! here. Revalidate IDs through the live account before displaying a mark.

use super::{Failure, LIMIT, RemoteDismissals, digest};
use crate::jellyfin::direct::same_file::SameFile;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Mark {
    pub(super) item: Uuid,
    pub(super) revision: String,
    pub(super) when: u64,
    pub(super) position: f64,
    pub(super) duration: f64,
    pub(super) finished: bool,
    pub(super) preview: Option<f64>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    identity: String,
    sync: bool,
    marks: Vec<Mark>,
}

/// The places as they can be shown. A copy of them has no document, so it can never be written
/// over newer ones.
#[derive(Clone)]
pub(super) struct Pages {
    book: Book,
    previous_keys: Option<(String, RemoteDismissals)>,
    days: u16,
}

pub(super) struct Profile {
    pages: Pages,
    file: PathBuf,
    writable: bool,
    /// How often the folder had been cleared when `book` was read.
    clearings: u64,
}

const PREFIX: &str = "jellyfin-viewing-v1-";

/// How often each folder was cleared. Held while a document is written or removed, so that no
/// client writes back what the viewer cleared.
fn folders() -> MutexGuard<'static, HashMap<PathBuf, u64>> {
    static FOLDERS: LazyLock<Mutex<HashMap<PathBuf, u64>>> = LazyLock::new(Mutex::default);
    FOLDERS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn clearings_of(folder: &Path) -> u64 {
    folders().get(folder).copied().unwrap_or(0)
}

/// Take the consent back in the document of a profile that is not loaded. One that is not there
/// has none.
pub(super) fn withdraw_consent(file: &Path) -> Result<(), Failure> {
    let _folders = folders();
    if matches!(file.symlink_metadata(), Err(error) if error.kind() == io::ErrorKind::NotFound) {
        return Ok(());
    }
    let identity = file
        .file_stem()
        .and_then(|name| name.to_str()?.strip_prefix(PREFIX))
        .ok_or(Failure::HistoryStore)?;
    let mut book = Profile::read(file, identity).ok_or(Failure::HistoryStore)?;
    if !book.sync {
        return Ok(());
    }
    book.sync = false;
    write(file, &book)
}

/// Remove the places of every account in `directory`. With `consents` the answer whether a
/// server may be told stays. Returns whether all of them went.
pub(in crate::jellyfin) fn clear_all(directory: &Path, consents: bool) -> bool {
    let mut folders = folders();
    *folders.entry(directory.to_owned()).or_default() += 1;
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => return error.kind() == io::ErrorKind::NotFound,
    };
    let mut all = true;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(identity) = name
            .strip_prefix(PREFIX)
            .and_then(|name| name.strip_suffix(".json"))
        else {
            continue;
        };
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        let agreed = Profile::read(&path, identity).filter(|book| consents && book.sync);
        all &= match agreed {
            Some(mut book) => {
                book.marks.clear();
                write(&path, &book).is_ok()
            }
            None => fs::remove_file(&path).is_ok(),
        };
    }
    all
}

fn write(path: &Path, book: &Book) -> Result<(), Failure> {
    let mut staging = tempfile::NamedTempFile::new_in(path.parent().ok_or(Failure::HistoryStore)?)
        .map_err(|_| Failure::HistoryStore)?;
    serde_json::to_writer(&mut staging, book).map_err(|_| Failure::HistoryStore)?;
    staging
        .flush()
        .and_then(|_| staging.as_file().sync_all())
        .map_err(|_| Failure::HistoryStore)?;
    staging.persist(path).map_err(|_| Failure::HistoryStore)?;
    Ok(())
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Pages {
    pub(super) fn key(&self, id: Uuid) -> String {
        let current = digest(&format!("{}:{id}", self.book.identity));
        if let Some((prior, edits)) = &self.previous_keys {
            let old = digest(&format!("{prior}:{id}"));
            let edited = |key: &str| edits.history_hidden(key, 0) || edits.shelf_hidden(key, 0);
            if edited(&old) && !edited(&current) {
                return old;
            }
        }
        current
    }

    pub(super) fn kept(&self, when: u64) -> bool {
        self.days == 0 || now().saturating_sub(when) <= u64::from(self.days) * 86_400
    }

    pub(super) fn missing(&self, seen: &HashSet<Uuid>) -> Vec<Uuid> {
        let mut ids = seen.clone();
        self.book
            .marks
            .iter()
            .map(|m| m.item)
            .filter(|id| ids.insert(*id))
            .collect()
    }

    pub(super) fn latest(&self, id: Uuid) -> Option<&Mark> {
        self.book.marks.iter().find(|mark| mark.item == id)
    }

    /// The last place in this file of a title.
    pub(super) fn place_in(&self, id: Uuid, file: &SameFile) -> Option<&Mark> {
        let mut marks = self.book.marks.iter();
        marks.find(|mark| mark.item == id && file.has(&mark.revision))
    }
}

impl std::ops::Deref for Profile {
    type Target = Pages;

    fn deref(&self) -> &Pages {
        &self.pages
    }
}

impl Profile {
    /// For a request that shows the places while others are written.
    pub(super) fn pages(&self) -> Pages {
        self.pages.clone()
    }

    pub(super) fn name(&self) -> String {
        format!("{PREFIX}{}.json", self.book.identity)
    }

    pub(super) fn load(identity: &str, directory: PathBuf, days: u16) -> Self {
        let mut profile = Self {
            pages: Pages {
                book: Book {
                    identity: identity.to_owned(),
                    sync: false,
                    marks: Vec::new(),
                },
                previous_keys: None,
                days,
            },
            file: directory.join(format!("{PREFIX}{identity}.json")),
            clearings: folders().get(&directory).copied().unwrap_or(0),
            writable: false,
        };
        // An unreadable or unknown document is never replaced with defaults.
        if !directory.is_absolute()
            || fs::create_dir_all(&directory).is_err()
            || !directory.symlink_metadata().is_ok_and(|m| m.is_dir())
        {
            return profile;
        }
        match profile.file.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Ok(meta) if meta.is_file() && meta.len() <= 256 * 1024 => {
                let Some(book) = Self::read(&profile.file, identity) else {
                    return profile;
                };
                profile.pages.book = book;
            }
            _ => return profile,
        }
        profile.writable = true;
        let _ = profile.retain(days);
        profile
    }

    fn read(path: &Path, identity: &str) -> Option<Book> {
        let book: Book = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        if book.identity != identity
            || book.marks.len() > LIMIT
            || book.marks.iter().any(|mark| {
                mark.duration <= 0.0
                    || mark.position < 0.0
                    || mark.position > mark.duration
                    || mark.preview.is_some_and(|p| p < 0.0 || p >= mark.duration)
                    || mark.revision.len() > 64
            })
        {
            return None;
        }
        Some(book)
    }

    /// Local opt-in for a move from a previous address to a verified HTTPS
    /// account. Never enumerate profiles, contact the old origin, or transfer
    /// consent. Both profile keys must match the authenticated server and user.
    pub(super) fn import_previous(
        &mut self,
        server: Uuid,
        user: Uuid,
        dismissals: impl FnOnce() -> RemoteDismissals,
    ) {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Transfer {
            previous_origin: String,
        }
        if !self.writable {
            return;
        }
        let request = self.file.with_file_name(format!(
            "jellyfin-import-v1-{}.json",
            self.pages.book.identity
        ));
        let receipt = request.with_extension("applied");
        let done = receipt.try_exists().unwrap_or(true);
        let input = if done { &receipt } else { &request };
        if !input
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 4096)
        {
            return;
        }
        let Some(transfer) = fs::read(input)
            .ok()
            .and_then(|b| serde_json::from_slice::<Transfer>(&b).ok())
        else {
            return;
        };
        let base = transfer.previous_origin.trim().trim_end_matches('/');
        let prior = digest(&format!("{base}\0{server}\0{user}"));
        if prior == self.pages.book.identity || base.contains('\0') {
            return;
        }
        if !done {
            let source = self
                .file
                .with_file_name(format!("jellyfin-viewing-v1-{prior}.json"));
            if !source
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= 256 * 1024)
            {
                return;
            }
            let Some(previous) = Self::read(&source, &prior) else {
                return;
            };
            self.pages
                .book
                .marks
                .extend(previous.marks.into_iter().filter(|mark| {
                    self.pages.days == 0
                        || now().saturating_sub(mark.when) <= u64::from(self.pages.days) * 86_400
                }));
            // Stable ordering keeps the destination mark on a tie. Alternate
            // cuts of a title retain their own playback positions.
            self.pages
                .book
                .marks
                .sort_by_key(|m| std::cmp::Reverse(m.when));
            let mut seen = HashSet::new();
            self.pages
                .book
                .marks
                .retain(|m| seen.insert((m.item, m.revision.clone())));
            self.pages.book.marks.truncate(LIMIT);
            if self.save().is_err() || fs::rename(&request, &receipt).is_err() {
                self.writable = false;
            }
        }
        // Native History owns these edits. Keep its existing keys usable
        // across relaunches, including Undo, without rewriting history.json.
        self.pages.previous_keys = Some((prior, dismissals()));
    }

    pub(super) fn folder(&self) -> &Path {
        self.file.parent().unwrap_or(Path::new(""))
    }

    pub(super) fn clearings(&self) -> u64 {
        clearings_of(self.folder())
    }

    /// How often the folder had been cleared when the places here were read.
    pub(super) fn read_at(&self) -> u64 {
        self.clearings
    }

    pub(super) fn cleared_since(&self, clearings: u64) -> bool {
        self.clearings() != clearings
    }

    /// Drop what was read before the folder was cleared. Returns whether it was.
    pub(super) fn renew(&mut self) -> bool {
        let clearings = self.clearings();
        let cleared = clearings != self.clearings;
        if cleared {
            self.clearings = clearings;
            self.pages.book.marks.clear();
        }
        cleared
    }

    pub(super) fn sync_enabled(&self) -> bool {
        self.pages.book.sync && self.writable()
    }
    pub(super) fn writable(&self) -> bool {
        self.writable
    }

    /// Includes both the native profile directory and the authenticated
    /// account digest, even if this document is currently unreadable.
    pub(super) fn document_path(&self) -> &Path {
        &self.file
    }

    pub(super) fn consent(&mut self, enabled: bool) -> Result<(), Failure> {
        self.pages.book.sync = enabled;
        loop {
            if self.save().is_err() {
                self.pages.book.sync = false;
                return Err(Failure::HistoryStore);
            }
            // A clearing at this moment kept the answer from before.
            if !self.renew() {
                return Ok(());
            }
        }
    }

    pub(super) fn clear(&mut self) -> Result<(), Failure> {
        self.pages.book.marks.clear();
        self.save()
    }

    pub(super) fn retain(&mut self, days: u16) -> Result<(), Failure> {
        self.pages.days = days;
        let len = self.pages.book.marks.len();
        if days != 0 {
            let cutoff = now().saturating_sub(u64::from(days) * 86_400);
            self.pages.book.marks.retain(|mark| mark.when >= cutoff);
        }
        if len != self.pages.book.marks.len() {
            self.save()?;
        }
        Ok(())
    }

    /// The last place comes first. One that had to wait goes behind those that are `newer`. A file
    /// has one place, so this one replaces any that `file` has under a former name.
    pub(super) fn record(
        &mut self,
        mark: Mark,
        file: &SameFile,
        newer: impl Fn(&Mark) -> bool,
    ) -> Result<(), Failure> {
        self.pages
            .book
            .marks
            .retain(|m| m.item != mark.item || !file.has(&m.revision));
        let marks = &mut self.pages.book.marks;
        let index = marks.iter().rposition(newer).map_or(0, |last| last + 1);
        marks.insert(index, mark);
        self.pages.book.marks.truncate(LIMIT);
        self.save()
    }

    fn save(&self) -> Result<(), Failure> {
        if !self.writable {
            return Err(Failure::HistoryStore);
        }
        let folder = self.file.parent().ok_or(Failure::HistoryStore)?;
        let folders = folders();
        if folders.get(folder).copied().unwrap_or(0) != self.clearings {
            return Ok(()); // cleared this moment: the next request reads that
        }
        write(&self.file, &self.pages.book)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An Apple TV keeps a copy in the settings of the app, which hold 500 KB.
    #[test]
    fn a_full_document_is_small() {
        let mark = Mark {
            item: Uuid::max(),
            revision: "f".repeat(64),
            when: u64::from(u32::MAX),
            position: 12345.678901234567,
            duration: 12345.678901234567,
            finished: false,
            preview: Some(12345.678901234567),
        };
        let book = Book {
            identity: "f".repeat(64),
            sync: false,
            marks: vec![mark; LIMIT],
        };
        assert!(serde_json::to_vec(&book).unwrap().len() < 100_000);
    }
}
