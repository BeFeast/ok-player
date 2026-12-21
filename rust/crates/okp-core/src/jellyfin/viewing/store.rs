//! No title, artwork, file path, URL, opaque handoff or credential belongs
//! here. Revalidate IDs through the live account before displaying a mark.

use super::{Failure, LIMIT, RemoteDismissals, digest};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    identity: String,
    sync: bool,
    marks: Vec<Mark>,
}

pub(super) struct Profile {
    book: Book,
    previous_keys: Option<(String, RemoteDismissals)>,
    file: PathBuf,
    writable: bool,
    days: u16,
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Profile {
    pub(super) fn load(identity: &str, directory: PathBuf, days: u16) -> Self {
        let mut profile = Self {
            book: Book {
                identity: identity.to_owned(),
                sync: false,
                marks: Vec::new(),
            },
            file: directory.join(format!("jellyfin-viewing-v1-{identity}.json")),
            previous_keys: None,
            writable: false,
            days,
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
                profile.book = book;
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
        let request = self
            .file
            .with_file_name(format!("jellyfin-import-v1-{}.json", self.book.identity));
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
        if prior == self.book.identity || base.contains('\0') {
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
            self.book
                .marks
                .extend(previous.marks.into_iter().filter(|mark| {
                    self.days == 0
                        || now().saturating_sub(mark.when) <= u64::from(self.days) * 86_400
                }));
            // Stable ordering keeps the destination mark on a tie. Alternate
            // cuts of a title retain their own playback positions.
            self.book.marks.sort_by_key(|m| std::cmp::Reverse(m.when));
            let mut seen = HashSet::new();
            self.book
                .marks
                .retain(|m| seen.insert((m.item, m.revision.clone())));
            self.book.marks.truncate(LIMIT);
            if self.save().is_err() || fs::rename(&request, &receipt).is_err() {
                self.writable = false;
            }
        }
        // Native History owns these edits. Keep its existing keys usable
        // across relaunches, including Undo, without rewriting history.json.
        self.previous_keys = Some((prior, dismissals()));
    }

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

    pub(super) fn sync_enabled(&self) -> bool {
        self.book.sync && self.writable()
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
        self.book.sync = enabled;
        if self.save().is_err() {
            self.book.sync = false;
            return Err(Failure::HistoryStore);
        }
        Ok(())
    }

    pub(super) fn clear(&mut self) -> Result<(), Failure> {
        self.book.marks.clear();
        self.save()
    }

    pub(super) fn kept(&self, when: u64) -> bool {
        self.days == 0 || now().saturating_sub(when) <= u64::from(self.days) * 86_400
    }

    pub(super) fn retain(&mut self, days: u16) -> Result<(), Failure> {
        self.days = days;
        let len = self.book.marks.len();
        if days != 0 {
            let cutoff = now().saturating_sub(u64::from(days) * 86_400);
            self.book.marks.retain(|mark| mark.when >= cutoff);
        }
        if len != self.book.marks.len() {
            self.save()?;
        }
        Ok(())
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

    pub(super) fn edition(&self, id: Uuid, revision: &str) -> Option<&Mark> {
        self.book
            .marks
            .iter()
            .find(|mark| mark.item == id && mark.revision == revision)
    }

    pub(super) fn record(&mut self, mark: Mark) -> Result<(), Failure> {
        self.book
            .marks
            .retain(|m| m.item != mark.item || m.revision != mark.revision);
        self.book.marks.insert(0, mark);
        self.book.marks.truncate(LIMIT);
        self.save()
    }

    fn save(&self) -> Result<(), Failure> {
        if !self.writable {
            return Err(Failure::HistoryStore);
        }
        let path = &self.file;
        let mut staging =
            tempfile::NamedTempFile::new_in(path.parent().ok_or(Failure::HistoryStore)?)
                .map_err(|_| Failure::HistoryStore)?;
        serde_json::to_writer(&mut staging, &self.book).map_err(|_| Failure::HistoryStore)?;
        staging
            .flush()
            .and_then(|_| staging.as_file().sync_all())
            .map_err(|_| Failure::HistoryStore)?;
        staging.persist(path).map_err(|_| Failure::HistoryStore)?;
        Ok(())
    }
}
