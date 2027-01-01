//! User-imported subtitles for one Jellyfin edition.

use super::SubtitleChoices;
use super::subtitle_choices::{LOCK_TRIES, lock, now, persist_bounded, persist_films, read_store};
use crate::sha256sums::sha256_hex;
use crate::subtitle_sidecars::Language;
use crate::track_label::subtitle_language;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File};
use std::io;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const MAX_FILE_BYTES: u64 = 5 << 20;
pub const MAX_FILM_FILES: usize = 20;
pub const MAX_TOTAL_BYTES: u64 = 200 << 20;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SubtitleEdition {
    pub account: String,
    pub item: String,
    pub edition: String,
}

impl SubtitleEdition {
    pub fn key(&self) -> String {
        super::viewing::digest(&format!(
            "{}\n{}\n{}",
            self.account, self.item, self.edition
        ))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleOrigin {
    Added,
    Found,
    Scribe,
}

#[derive(Clone, Debug, Serialize)]
pub struct StoredSubtitle {
    pub id: String,
    pub path: PathBuf,
    pub label: String,
    pub language: String,
}

/// Keeps this edition out of eviction until the shell closes or replaces its opening.
#[derive(Debug)]
pub struct OpenSubtitleEdition {
    edition: SubtitleEdition,
    root: PathBuf,
    token: uuid::Uuid,
    _lease: File,
}

#[derive(Deserialize, Serialize)]
struct Lease {
    of: SubtitleEdition,
    token: uuid::Uuid,
}

#[derive(Clone, Deserialize, Serialize)]
struct Asset {
    id: String,
    extension: String,
    label: String,
    language: String,
    bytes: u64,
    added: f64,
}

impl Asset {
    fn name(&self) -> String {
        format!("{}.{}", self.id, self.extension)
    }

    fn stored(self, folder: &Path) -> StoredSubtitle {
        StoredSubtitle {
            path: folder.join(self.name()),
            id: self.id,
            label: self.label,
            language: self.language,
        }
    }
}

fn assets(entry: &Value) -> impl Iterator<Item = Asset> + '_ {
    entry["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| {
            let asset: Asset = serde_json::from_value(file.clone()).ok()?;
            (digest_name(&asset.id)
                && matches!(asset.extension.as_str(), "srt" | "ass")
                && (1..=MAX_FILE_BYTES).contains(&asset.bytes))
            .then_some(asset)
        })
}

fn digest_name(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn id_from_stored_path(path: &str) -> Option<&str> {
    let path = Path::new(path);
    let folder = path.parent()?;
    let id = path.file_stem()?.to_str()?;
    (folder.parent()?.file_name()? == "jellyfin-subtitle-files"
        && digest_name(folder.file_name()?.to_str()?)
        && digest_name(id))
    .then_some(id)
}

pub(super) fn matches_stored_path(path: &str, film: &str, id: &str) -> bool {
    id_from_stored_path(path) == Some(id)
        && Path::new(path)
            .parent()
            .and_then(Path::file_name)
            .and_then(|it| it.to_str())
            == Some(film)
}

fn root(file: &Path) -> PathBuf {
    file.with_file_name("jellyfin-subtitle-files")
}

/// For work on a thread of its own. Another player holds the lock for as long as its disk takes, and a file
/// that is not kept for that would be gone at the next opening. None when nobody wants it any more.
const LOCK_WAIT: Duration = Duration::from_secs(30);

fn lock_while(file: &Path, current: &impl Fn() -> bool) -> io::Result<Option<File>> {
    let until = Instant::now() + LOCK_WAIT;
    while current() {
        match lock(file, LOCK_TRIES) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < until => {}
            result => return result.map(Some),
        }
    }
    Ok(None)
}

fn private_dir(path: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Err(error)
            if error.kind() == io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(path)?.is_dir() =>
        {
            Ok(())
        }
        result => result,
    }
}

fn absent_ok(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// The lock is held. If something keeps the files from going, the wish stays for the next time.
pub(super) fn clear_files(file: &Path) -> io::Result<()> {
    let root = root(file);
    if root.try_exists()? {
        note_removal(file, &Removal::All)?;
        absent_ok(fs::remove_dir_all(root))?;
    }
    absent_ok(fs::remove_dir_all(removals(file)))
}

fn lease(path: &Path) -> Option<Lease> {
    serde_json::from_reader(File::open(path).ok()?.take(4096)).ok()
}

fn busy(path: &Path) -> bool {
    File::open(path.join(".open")).is_ok_and(|file| file.try_lock().is_err())
}

pub(super) fn edition_is_open(file: &Path, key: &str) -> bool {
    digest_name(key) && busy(&root(file).join(key))
}

pub(super) fn remove_evicted_edition(file: &Path, key: &str) -> io::Result<()> {
    if digest_name(key) {
        absent_ok(fs::remove_dir_all(root(file).join(key)))?;
    }
    Ok(())
}

/// Shared with legacy selection and delay writes through the same index and lock.
impl SubtitleChoices {
    /// Discard orphaned payloads left by an interrupted write or by an older player.
    pub fn reconcile_stored_subtitles(&self, private: bool) -> io::Result<()> {
        let Some(file) = self.file.as_deref().filter(|_| !private) else {
            return Ok(());
        };
        let root = root(file);
        if !root.try_exists()? {
            return Ok(());
        }
        let Some(_lock) = lock_while(file, &|| true)? else {
            return Ok(());
        };
        let mut films = read_store(file, self.legacy.as_deref())?;
        finish_removals(file, &mut films)?;
        reconcile(&root, &films)
    }

    pub fn open_subtitle_edition(
        &self,
        edition: &SubtitleEdition,
        private: bool,
    ) -> io::Result<Option<(OpenSubtitleEdition, Vec<StoredSubtitle>)>> {
        self.open_subtitle_edition_while(edition, || !private)
    }

    /// Waits for another player that writes, for as long as the opening is `current`.
    pub fn open_subtitle_edition_while(
        &self,
        edition: &SubtitleEdition,
        current: impl Fn() -> bool,
    ) -> io::Result<Option<(OpenSubtitleEdition, Vec<StoredSubtitle>)>> {
        let Some(file) = self.file.as_deref().filter(|_| edition.valid()) else {
            return Ok(None);
        };
        let Some(_lock) = lock_while(file, &current)? else {
            return Ok(None);
        };
        let mut films = read_store(file, self.legacy.as_deref())?;
        let root = root(file);
        private_dir(&root)?;
        let key = edition.key();
        let folder = root.join(&key);
        finish_removals(file, &mut films)?;
        reconcile(&root, &films)?;
        private_dir(&folder)?;
        let path = folder.join(".open");
        let info = match lease(&path) {
            Some(info) if info.of == *edition => info,
            _ => {
                let info = Lease {
                    of: edition.clone(),
                    token: uuid::Uuid::new_v4(),
                };
                write_private(&path, &serde_json::to_vec(&info)?)?;
                info
            }
        };
        let handle = File::open(&path)?;
        handle.try_lock_shared().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => io::ErrorKind::WouldBlock.into(),
            std::fs::TryLockError::Error(error) => error,
        })?;
        let mut valid = Vec::new();
        if let Some(entry) = films.get_mut(&key) {
            let files = assets(entry);
            for asset in files {
                let path = folder.join(asset.name());
                if read_bytes(&path)?.is_some_and(|bytes| sha256_hex(&bytes) == asset.id) {
                    valid.push(asset);
                } else {
                    absent_ok(fs::remove_file(path))?;
                }
            }
            if entry.get("files").is_some() && entry["files"] != json!(valid) {
                entry["files"] = json!(valid);
                persist_films(file, &films)?;
            }
        }
        let open = OpenSubtitleEdition {
            edition: edition.clone(),
            root,
            token: info.token,
            _lease: handle,
        };
        Ok(Some((
            open,
            valid
                .into_iter()
                .map(|asset| asset.stored(&folder))
                .collect(),
        )))
    }

    /// Call after the engine accepts the import. The lease must belong to that opening.
    /// Returns None for private, expired, unsupported or over-budget imports.
    pub fn store_subtitle(
        &self,
        open: &OpenSubtitleEdition,
        path: &Path,
        origin: SubtitleOrigin,
        language: &str,
        private: bool,
    ) -> io::Result<Option<StoredSubtitle>> {
        self.store_subtitle_while(open, path, origin, language, || !private)
    }

    /// Check the opening again after the source read and after waiting for the index lock.
    pub fn store_subtitle_while(
        &self,
        open: &OpenSubtitleEdition,
        path: &Path,
        origin: SubtitleOrigin,
        language: &str,
        current: impl Fn() -> bool,
    ) -> io::Result<Option<StoredSubtitle>> {
        self.store_with_budget(open, path, origin, language, current, MAX_TOTAL_BYTES)
    }

    fn store_with_budget(
        &self,
        open: &OpenSubtitleEdition,
        path: &Path,
        origin: SubtitleOrigin,
        language: &str,
        current: impl Fn() -> bool,
        budget: u64,
    ) -> io::Result<Option<StoredSubtitle>> {
        let Some(file) = self.file.as_deref().filter(|_| current()) else {
            return Ok(None);
        };
        if root(file) != open.root {
            return Ok(None);
        }
        let extension = path
            .extension()
            .and_then(|it| it.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let extension = match extension.as_str() {
            "srt" => "srt",
            "ass" | "ssa" => "ass",
            _ => return Ok(None),
        };
        let Some(bytes) = read_bytes(path)? else {
            return Ok(None);
        };
        let Some(_lock) = lock_while(file, &current)? else {
            return Ok(None);
        };
        let key = open.edition.key();
        let folder = open.root.join(&key);
        let mut films = read_store(file, self.legacy.as_deref())?;
        finish_removals(file, &mut films)?;
        if !current() || lease(&folder.join(".open")).is_none_or(|info| info.token != open.token) {
            return Ok(None);
        }
        let id = sha256_hex(&bytes);
        reconcile(&open.root, &films)?;
        let added = now();
        let entry = films
            .entry(&key)
            .or_insert_with(|| json!({"used": added, "delay": 0.0}));
        let mut files: Vec<_> = assets(entry).collect();
        if let Some(old) = files.iter().find(|asset| asset.id == id) {
            let stored = old.clone().stored(&folder);
            if read_bytes(&stored.path)?.is_none_or(|bytes| sha256_hex(&bytes) != id) {
                write_private(&stored.path, &bytes)?;
            }
            return Ok(Some(stored));
        }
        if files.len() >= MAX_FILM_FILES {
            return Ok(None); // this edition is open, so cannot be evicted
        }
        let language: String = language
            .chars()
            .filter(|it| !it.is_control())
            .take(32)
            .collect();
        let name = subtitle_language(Some(&language)).unwrap_or_else(|| "Unknown language".into());
        let language = Language::of_code(&language)
            .map_or("und", Language::tag)
            .to_owned();
        let kind = match origin {
            SubtitleOrigin::Added => "Added",
            SubtitleOrigin::Found => "Found",
            SubtitleOrigin::Scribe => "Scribe",
        };
        let asset = Asset {
            id,
            extension: extension.into(),
            label: format!("{name} · {kind}"),
            language,
            bytes: bytes.len() as u64,
            added,
        };
        files.push(asset.clone());
        entry["of"] = json!(open.edition);
        entry["files"] = json!(files);
        let mut total = 0u64;
        let mut candidates = Vec::new();
        for (film, entry) in &films {
            let eligible = digest_name(film) && film != &key && !busy(&open.root.join(film));
            for asset in assets(entry) {
                total = total.saturating_add(asset.bytes);
                if eligible {
                    candidates.push((film.clone(), asset));
                }
            }
        }
        candidates.sort_by(|a, b| {
            a.1.added
                .total_cmp(&b.1.added)
                .then_with(|| a.1.id.cmp(&b.1.id))
        });
        let mut evictions = Vec::new();
        for (film, old) in candidates {
            if total <= budget {
                break;
            }
            total -= old.bytes;
            let Some(entry) = films.get_mut(&film) else {
                continue;
            };
            let files: Vec<_> = assets(entry).filter(|asset| asset.id != old.id).collect();
            entry["files"] = json!(files);
            evictions.push(open.root.join(film).join(old.name()));
        }
        if total > budget || !current() {
            return Ok(None);
        }
        // Commit the index before deleting anything. If interrupted, reconciliation removes
        // unreferenced files and an opening discards entries whose payload never arrived.
        persist_bounded(file, &mut films, |film| film == key)?;
        for path in evictions {
            absent_ok(fs::remove_file(path))?;
        }
        let stored = asset.stored(&folder);
        write_private(&stored.path, &bytes)?;
        Ok(Some(stored))
    }

    /// Remove all editions of an item, or all files belonging to a signed-out account.
    ///
    /// The wish is written down first, and that waits for nobody. When another player holds the store, this
    /// one goes on: the files are removed as soon as the store is free, or else before the next film opens
    /// or at the next launch. Until then nobody is offered them.
    pub fn remove_subtitle_editions(
        &mut self,
        account: &str,
        item: Option<&str>,
    ) -> io::Result<()> {
        self.remove_editions(account, item, false)
    }

    /// Wait on the storage worker so the final result can be shown to the viewer.
    pub fn remove_subtitle_editions_on_worker(
        &mut self,
        account: &str,
        item: Option<&str>,
    ) -> io::Result<()> {
        self.remove_editions(account, item, true)
    }

    fn remove_editions(&mut self, account: &str, item: Option<&str>, wait: bool) -> io::Result<()> {
        let Some(file) = self.file.clone() else {
            return Ok(());
        };
        if !root(&file).try_exists()? {
            return Ok(()); // no player has ever kept a file here
        }
        let wish = Removal::Films {
            account: account.to_owned(),
            item: item.map(str::to_owned),
        };
        let noted = note_removal(&file, &wish);
        let locked = if wait {
            lock_while(&file, &|| true).map(|lock| lock.expect("removal remains current"))
        } else {
            lock(&file, LOCK_TRIES)
        };
        match locked {
            Ok(_lock) => {
                let mut films = read_store(&file, self.legacy.as_deref())?;
                if noted.is_err() {
                    carry_out(&file, &mut films, &wish)?;
                }
                finish_removals(&file, &mut films)?;
                reconcile(&root(&file), &films)
            }
            Err(error) if !wait && error.kind() == io::ErrorKind::WouldBlock => {
                noted?;
                self.finish_removals_soon()
            }
            Err(error) => Err(error),
        }
    }

    /// The same for a thread that may wait for nothing, not even for a moment. The wish is on the disk when
    /// this returns, so the player can be closed right after it.
    pub fn remove_subtitle_editions_soon(
        &self,
        account: &str,
        item: Option<&str>,
    ) -> io::Result<()> {
        let Some(file) = self.file.as_deref() else {
            return Ok(());
        };
        if !root(file).try_exists()? {
            return Ok(());
        }
        let wish = Removal::Films {
            account: account.to_owned(),
            item: item.map(str::to_owned),
        };
        note_removal(file, &wish)?;
        self.finish_removals_soon()
    }

    /// The history is cleared, and another player holds the store.
    pub(super) fn remove_all_files_soon(&self) -> io::Result<()> {
        let Some(file) = self.file.as_deref() else {
            return Ok(());
        };
        if !root(file).try_exists()? {
            return Ok(());
        }
        note_removal(file, &Removal::All)?;
        self.finish_removals_soon()
    }

    fn finish_removals_soon(&self) -> io::Result<()> {
        let Some(file) = self.file.clone() else {
            return Ok(());
        };
        let legacy = self.legacy.clone();
        std::thread::Builder::new()
            .name("okp-subtitle-removal".into())
            .spawn(move || {
                let removed = lock_while(&file, &|| true).and_then(|_lock| {
                    let mut films = read_store(&file, legacy.as_deref())?;
                    finish_removals(&file, &mut films)
                });
                if let Err(error) = removed {
                    eprintln!("Stored subtitles are removed later: {error}");
                }
            })
            .map(|_| ())
    }

    pub(super) fn has_stored_subtitle(&self, film: &str, id: &str) -> bool {
        let Some(file) = self.file.as_deref() else {
            return false;
        };
        if let Some(kept) = self.cached_kept(film, id) {
            return kept;
        }
        digest_name(film)
            && digest_name(id)
            && !has_removals(file)
            && read_store(file, self.legacy.as_deref()).is_ok_and(|films| {
                Self::kept_ids(file, film, films.get(film)).any(|kept| kept == id)
            })
    }

    pub(super) fn kept_ids<'a>(
        file: &'a Path,
        film: &'a str,
        entry: Option<&'a Value>,
    ) -> impl Iterator<Item = String> + 'a {
        entry.into_iter().flat_map(assets).filter_map(move |asset| {
            (digest_name(film) && root(file).join(film).join(asset.name()).is_file())
                .then_some(asset.id)
        })
    }
}

/// What is still to be removed. Each wish is a file of its own beside the store, so that it can be written
/// while another player holds the lock. All that opens or changes the store carries them out first.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Removal {
    Films {
        account: String,
        item: Option<String>,
    },
    /// The history was cleared.
    All,
}

pub(super) fn removals(file: &Path) -> PathBuf {
    file.with_file_name("jellyfin-subtitle-removals")
}

fn note_removal(file: &Path, wish: &Removal) -> io::Result<()> {
    let folder = removals(file);
    private_dir(&folder)?;
    // The thread of a window asks for this. The system has the wish when the player is closed next.
    stage(
        &folder.join(format!("{}.json", uuid::Uuid::new_v4())),
        &serde_json::to_vec(wish)?,
        false,
    )
}

fn wish_at(path: &Path) -> Option<Removal> {
    let is_whole = path.extension().is_some_and(|it| it == "json");
    serde_json::from_slice(&fs::read(path).ok().filter(|_| is_whole)?).ok()
}

pub(super) fn has_removals(file: &Path) -> bool {
    let wishes = fs::read_dir(removals(file)).into_iter().flatten();
    wishes.flatten().any(|it| wish_at(&it.path()).is_some())
}

/// What a player that broke off has left of a wish. Another one may be writing one at this moment.
const BROKEN_OFF: Duration = Duration::from_secs(3600);

/// Under the lock. A wish goes only once it is carried out.
fn finish_removals(file: &Path, films: &mut Map<String, Value>) -> io::Result<()> {
    let folder = match fs::read_dir(removals(file)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        folder => folder?,
    };
    for wish in folder {
        let entry = wish?;
        let path = entry.path();
        // One that a newer version has written stays for that.
        if let Some(wish) = wish_at(&path) {
            carry_out(file, films, &wish)?;
            absent_ok(fs::remove_file(path))?;
        } else if path.extension().is_none_or(|it| it != "json")
            && entry
                .metadata()
                .and_then(|it| it.modified())
                .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > BROKEN_OFF))
        {
            absent_ok(fs::remove_file(path))?;
        }
    }
    Ok(())
}

fn carry_out(file: &Path, films: &mut Map<String, Value>, wish: &Removal) -> io::Result<()> {
    let matches = |edition: &SubtitleEdition| match wish {
        Removal::Films { account, item } => {
            edition.account == *account && item.as_ref().is_none_or(|item| *item == edition.item)
        }
        Removal::All => true,
    };
    let mut changed = false;
    for entry in films.values_mut() {
        if let Ok(edition) = serde_json::from_value::<SubtitleEdition>(entry["of"].clone())
            && matches(&edition)
            && let Some(entry) = entry.as_object_mut()
        {
            changed |= entry.remove("files").is_some();
            entry.remove("of");
            for field in ["pick", "second"] {
                if entry
                    .get(field)
                    .is_some_and(|pick| pick.get("kept").is_some())
                {
                    entry.remove(field);
                }
            }
        }
    }
    if changed {
        persist_films(file, films)?;
    }
    for folder in directories(&root(file))? {
        if lease(&folder.join(".open")).is_some_and(|info| matches(&info.of)) {
            absent_ok(fs::remove_dir_all(folder))?;
        }
    }
    Ok(())
}

impl SubtitleEdition {
    fn valid(&self) -> bool {
        [&self.account, &self.item, &self.edition]
            .into_iter()
            .all(|part| !part.is_empty() && part.len() <= 512 && !part.contains(['\n', '\r']))
    }
}

fn read_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || !(1..=MAX_FILE_BYTES).contains(&metadata.len()) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    Ok((!bytes.is_empty() && bytes.len() as u64 <= MAX_FILE_BYTES).then_some(bytes))
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    stage(path, bytes, true)
}

/// `waits`: for the disk itself, not only for the system.
fn stage(path: &Path, bytes: &[u8], waits: bool) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    file.write_all(bytes)?;
    if waits {
        file.as_file().sync_all()?;
    }
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn directories(root: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::symlink_metadata(root) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "subtitle storage is not a directory",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    let listing = match fs::read_dir(root) {
        Ok(listing) => listing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut folders = Vec::new();
    for item in listing {
        let item = item?;
        if item.file_type()?.is_dir() && item.file_name().to_str().is_some_and(digest_name) {
            folders.push(item.path());
        }
    }
    Ok(folders)
}

fn reconcile(root: &Path, films: &Map<String, Value>) -> io::Result<()> {
    for folder in directories(root)? {
        let key = folder
            .file_name()
            .and_then(|key| key.to_str())
            .unwrap_or_default();
        let expected: BTreeMap<_, _> = films
            .get(key)
            .into_iter()
            .flat_map(assets)
            .map(|asset| (asset.name(), asset.bytes))
            .collect();
        if expected.is_empty() {
            // An older player makes room without a look at who has the film open. What plays keeps its
            // files, and they go once it is closed.
            if !busy(&folder) {
                absent_ok(fs::remove_dir_all(folder))?;
            }
            continue;
        }
        for item in fs::read_dir(folder)? {
            let item = item?;
            let name = item.file_name();
            let kind = item.file_type()?;
            if name == ".open" || kind.is_dir() {
                continue;
            }
            let recorded = name.to_str().and_then(|name| expected.get(name));
            if !kind.is_file() || recorded != Some(&item.metadata()?.len()) {
                absent_ok(fs::remove_file(item.path()))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
