//! `jellyfin-subtitles.json`: the subtitles and the delay that the viewer chose for the films of a
//! server, in the format of the Mac app.
//!
//! The second subtitle has the fields `second` and `secondRank` beside those of the first. A version
//! that does not know them reads the entry as before. All shared writers preserve those fields.
//!
//! `delays` has the delay of each subtitle by its name, and `delayOf` says whose the one `delay` is
//! that older versions read and write: see [`crate::subtitle_delays`].
//!
//! A key is a digest of the account, the film and its edition, so the file names none of them. A
//! file that this version does not understand is never written over: it may be that of a newer
//! one. Every write reads the file again under a lock and changes only the films that were chosen
//! for here, so a second player loses nothing.
//!
//! A choice that could not be written waits, and what another player has done since is newer: its
//! choice for the same film stays, and so does a cleared history. The lock file says when that was.

use super::subtitle_memory::OpenTrack;
use crate::subtitle_delays::{Moved, is_alike};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs::{File, TryLockError};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod background;
use background::Background;

const LIMIT: usize = 1000;
const LARGEST_FILE: u64 = 1 << 20;
/// Swift counts the seconds of a date from the first day of 2001.
const EPOCH_OF_SWIFT: f64 = 978_307_200.0;
/// How long another player may hold the lock. What is not written now goes with the next write.
pub(super) const LOCK_TRIES: u32 = 20;
/// To clear them is not made up for later, so it waits longer.
const LOCK_TRIES_TO_CLEAR: u32 = 200;
const LOCK_PAUSE: Duration = Duration::from_millis(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    Off,
    Kept {
        id: String,
    },
    /// A file of the server, by the server's own number.
    Sidecar {
        index: i32,
        language: String,
    },
    /// A track inside the film, by the number of the engine.
    Embedded {
        id: i64,
        language: Option<String>,
    },
}

impl Pick {
    fn to_json(&self) -> Value {
        match self {
            Self::Off => json!({"off": {}}),
            Self::Kept { id } => json!({"kept": {"id": id}}),
            Self::Sidecar { index, language } => {
                json!({"sidecar": {"index": index, "language": language}})
            }
            Self::Embedded { id, language } => {
                let mut track = json!({"id": id});
                if let Some(language) = language {
                    track["language"] = language.as_str().into();
                }
                json!({"embedded": track})
            }
        }
    }

    fn from_json(value: &Value) -> Option<Self> {
        let value = value.as_object().filter(|it| it.len() == 1)?;
        let (kind, it) = value.iter().next()?;
        match kind.as_str() {
            "off" => Some(Self::Off),
            "kept" => Some(Self::Kept {
                id: it["id"].as_str()?.to_owned(),
            }),
            "sidecar" => Some(Self::Sidecar {
                index: i32::try_from(it["index"].as_i64()?).ok()?,
                language: it["language"].as_str()?.to_owned(),
            }),
            "embedded" => Some(Self::Embedded {
                id: it["id"].as_i64()?,
                language: it["language"].as_str().map(str::to_owned),
            }),
            _ => None,
        }
    }
}

/// The two subtitles that can be on at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Place {
    #[default]
    First,
    Second,
}

impl Place {
    /// The names of its fields.
    fn fields(self) -> (&'static str, &'static str) {
        match self {
            Self::First => ("pick", "rank"),
            Self::Second => ("second", "secondRank"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    pub pick: Option<Pick>,
    /// Of the track, as with the server's: the full text, also when nothing is known, the one for
    /// the hard of hearing, or the forced one.
    pub rank: u8,
    /// The second subtitle. None when nothing is known of it.
    pub second: Option<Pick>,
    pub second_rank: u8,
    /// The delay of what was on: all that a player from before #1880 knows.
    pub delay: f64,
    /// The name of the subtitle that `delay` is of. See [`crate::subtitle_delays`].
    pub delay_of: Option<String>,
    /// The delay of each subtitle by its name. None in an entry of such a player.
    pub delays: Option<BTreeMap<String, f64>>,
    /// When the viewer last chose something for the film. None when that is in no file.
    pub(super) used: Option<f64>,
}

impl Choice {
    fn of_entry(entry: &Value) -> Self {
        let delays = entry["delays"].as_object().map(|delays| {
            let delays = delays.iter();
            delays
                .filter_map(|(name, delay)| Some((name.clone(), delay.as_f64()?)))
                .collect()
        });
        Self {
            pick: Pick::from_json(&entry["pick"]),
            rank: rank_of(&entry["rank"]),
            second: Pick::from_json(&entry["second"]),
            second_rank: rank_of(&entry["secondRank"]),
            delay: entry["delay"].as_f64().unwrap_or_default(),
            delay_of: entry["delayOf"].as_str().map(str::to_owned),
            delays,
            used: entry["used"].as_f64(),
        }
    }

    /// The common choice document, including both subtitle slots.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "pick": self.pick.as_ref().map(Pick::to_json),
            "rank": self.rank,
            "second": self.second.as_ref().map(Pick::to_json),
            "secondRank": self.second_rank,
            "delay": self.delay,
        })
    }

    pub(super) fn of(self, place: Place) -> Option<(Pick, u8)> {
        match place {
            Place::First => Some((self.pick?, self.rank)),
            Place::Second => Some((self.second?, self.second_rank)),
        }
    }

    /// What the film gets of the first and of the second subtitle as soon as it is open, when these
    /// are its own tracks: `Some(None)` is Off, and None leaves it open. A file of the server comes
    /// only later, and a track that is not there any more has to be looked for.
    #[must_use]
    pub fn inside(&self, tracks: &[OpenTrack]) -> [Option<Option<i64>>; 2] {
        let track = |pick: &Option<Pick>| match pick.as_ref()? {
            Pick::Off => Some(None),
            Pick::Sidecar { .. } | Pick::Kept { .. } => None,
            Pick::Embedded { id, language } => {
                let mut tracks = tracks.iter();
                let same =
                    |it: &OpenTrack| it.id == *id && it.file.is_none() && it.language == *language;
                tracks.any(same).then_some(Some(*id))
            }
        };
        let (first, second) = (track(&self.pick), track(&self.second));
        [
            first,
            second.filter(|it| it.is_none() || first != Some(*it)),
        ]
    }
}

/// What was chosen here and is not in the file yet, each with the time of the choice.
#[derive(Clone, Debug, Default)]
struct Change {
    /// With its rank.
    pick: Option<((Pick, u8), f64)>,
    second: Option<((Pick, u8), f64)>,
    /// By the name of the subtitle, None for one that has no delay any more.
    delays: BTreeMap<String, (Moved, f64)>,
    on: Option<(On, f64)>,
}

/// What the one delay of older players is of.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum On {
    /// The subtitle of this name.
    Track(String),
    /// Nothing is on. The delay waits for the first subtitle.
    Nothing(f64),
}

impl Change {
    /// What still holds beside the entry of the film in the file, and after the history was
    /// cleared at `cleared`. `own`: the time in that entry when it was written from here. A delay
    /// that rested meanwhile is older than that, and still the one that the viewer wants.
    fn holding(&self, entry: Option<&Value>, own: Option<&f64>, cleared: Option<f64>) -> Self {
        let used = entry.and_then(|entry| entry["used"].as_f64());
        // JSON gives a number back but for its last bit.
        let used = used.filter(|used| own.is_none_or(|own| (used - own).abs() > 1e-6));
        let now = now();
        // A time that is still to come was written by a clock that was wrong.
        let latest = [used, cleared].into_iter().flatten();
        let latest = latest.filter(|it| *it <= now).fold(f64::MIN, f64::max);
        Self {
            pick: self.pick.clone().filter(|(_, at)| *at >= latest),
            second: self.second.clone().filter(|(_, at)| *at >= latest),
            delays: {
                // Another player has written for the film since, but not for this subtitle. No delay
                // is as good as 0, which can stand there for the sake of another one.
                let is_as_before = |name: &str, moved: &Moved| {
                    let entry = entry.map(|entry| entry["delays"][name].as_f64());
                    let before = moved.before.unwrap_or_default();
                    entry.is_some_and(|it| is_same(it, before))
                };
                // That one is there for the first time.
                let is_new = entry.is_none_or(|entry| entry["delays"].is_null());
                let cleared = cleared.filter(|it| *it <= now).unwrap_or(f64::MIN);
                let delays = self.delays.iter().filter(|(name, (moved, at))| {
                    let is_untouched = is_as_before(name, moved);
                    if moved.is_own {
                        *at >= latest || *at >= cleared && is_untouched
                    } else {
                        *at >= cleared && (is_untouched || is_new && *at >= latest)
                    }
                });
                delays.map(|(name, it)| (name.clone(), *it)).collect()
            },
            on: self.on.clone().filter(|(_, at)| *at >= latest),
        }
    }

    /// Put it into the entry of the film. What a newer version has written beside this stays.
    fn apply(&self, entry: &mut Value) {
        let picks = [(Place::First, &self.pick), (Place::Second, &self.second)];
        for (place, change) in picks {
            let Some(((pick, kind), _)) = change else {
                continue;
            };
            let (field, rank) = place.fields();
            entry[field] = pick.to_json();
            // The full text goes without it, as in the files of before.
            if *kind != 0 {
                entry[rank] = (*kind).into();
            } else if let Some(entry) = entry.as_object_mut() {
                entry.remove(rank);
            }
        }
        if self.delays.is_empty() && self.on.is_none() {
            return;
        }
        if !entry["delays"].is_object() {
            entry["delays"] = json!({});
        }
        let of = entry["delayOf"].as_str().map(str::to_owned);
        let of = of.filter(|of| {
            let own = entry["delays"][of].as_f64().unwrap_or_default();
            is_same(entry["delay"].as_f64(), own)
        });
        if let Some(delays) = entry["delays"].as_object_mut() {
            for (name, (moved, _)) in &self.delays {
                match moved.now {
                    // It only comes to stand beside the one that was moved.
                    Some(_)
                        if !moved.is_own && moved.before.is_none() && delays.contains_key(name) =>
                    {
                        None
                    }
                    Some(delay) => delays.insert(name.clone(), delay.into()),
                    None => delays.remove(name),
                };
            }
            // Two players can have filled it together.
            while delays.len() > crate::subtitle_delays::LIMIT {
                let mut names = delays.keys();
                let Some(out) = names.find(|it| !self.delays.contains_key(*it)).cloned() else {
                    break;
                };
                delays.retain(|it, _| !is_alike(it, &out) || self.delays.contains_key(it));
            }
        }
        match self.on.as_ref().map(|(on, _)| on) {
            Some(On::Track(name)) => {
                entry["delay"] = entry["delays"][name].as_f64().unwrap_or_default().into();
                entry["delayOf"] = name.as_str().into();
            }
            Some(On::Nothing(delay)) => {
                entry["delay"] = (*delay).into();
                if let Some(entry) = entry.as_object_mut() {
                    entry.remove("delayOf");
                }
            }
            // Of the one that another player has on.
            None => {
                if let Some(of) = of {
                    entry["delay"] = entry["delays"][of].as_f64().unwrap_or_default().into();
                }
            }
        }
    }

    fn latest(&self) -> Option<f64> {
        let picks = [&self.pick, &self.second].into_iter().flatten();
        let times = picks.map(|(_, at)| *at);
        let delays = self.delays.values().map(|(_, at)| *at);
        let on = self.on.iter().map(|(_, at)| *at);
        times.chain(delays).chain(on).reduce(f64::max)
    }
}

/// JSON gives a number back but for its last bit.
fn is_same(one: Option<f64>, other: f64) -> bool {
    (one.unwrap_or_default() - other).abs() < 1e-6
}

/// As Swift counts it.
pub(super) fn now() -> f64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default().as_secs_f64() - EPOCH_OF_SWIFT
}

#[derive(Debug, Default)]
pub struct SubtitleChoices {
    /// None keeps them until the player quits.
    pub(super) file: Option<PathBuf>,
    /// Older macOS versions replace this file without taking the shared lock.
    pub(super) legacy: Option<PathBuf>,
    unsaved: BTreeMap<String, Change>,
    /// The time that each film has in the file since it was last written from here.
    written: BTreeMap<String, f64>,
    try_write: bool,
    background: Option<Background>,
}

/// No other player writes while this is held.
#[derive(Debug)]
pub struct LockToClear(Option<File>);

impl SubtitleChoices {
    #[must_use]
    pub fn at(file: PathBuf) -> Self {
        Self {
            file: Some(file),
            ..Self::default()
        }
    }

    /// Keep the old macOS file readable as a seed until this profile has its own locked store.
    /// An older process can then keep writing its file without replacing the new store.
    #[must_use]
    pub fn isolated_from_legacy(legacy: PathBuf) -> Self {
        Self {
            file: Some(legacy.with_file_name("jellyfin-subtitles-v2.json")),
            legacy: Some(legacy),
            ..Self::default()
        }
    }

    /// A handle to the same disk store without pending player choices.
    #[must_use]
    pub fn storage_handle(&self) -> Self {
        Self {
            file: self.file.clone(),
            legacy: self.legacy.clone(),
            ..Self::default()
        }
    }

    /// Keep contended choices in memory for the next write or settlement.
    pub fn avoid_waiting_for_index(&mut self) {
        self.try_write = true;
    }

    /// Use a serial disk worker for hosts whose event loop must never wait for the store.
    pub fn use_background_storage(&mut self) {
        if self.file.is_some() && self.background.is_none() {
            self.background = Some(Background::start(self.storage_handle()));
        }
    }

    pub fn has_background_storage(&self) -> bool {
        self.background.is_some()
    }

    /// Close the queue and return a handle to drain after leaving the event loop.
    pub fn finish_background_storage(&mut self) -> Option<std::thread::JoinHandle<()>> {
        let background = self.background.take()?;
        self.file = None;
        self.legacy = None;
        Some(background.finish())
    }

    /// Enqueue an operation behind pending choice writes and removals.
    pub fn on_storage_worker(&self, work: impl FnOnce(&mut Self) + Send + 'static) {
        if let Some(background) = &self.background {
            background.send(work);
        } else {
            work(&mut self.storage_handle());
        }
    }

    /// Request the choice for this film. An older reply is discarded when the film changes.
    pub(super) fn choice_ready(&mut self, film: &str) -> bool {
        self.background
            .as_mut()
            .is_none_or(|worker| worker.refresh(film))
    }

    pub(super) fn has_snapshot(&self, film: &str) -> bool {
        self.background
            .as_ref()
            .is_none_or(|worker| worker.has_snapshot(film))
    }

    pub(super) fn may_choose_without_snapshot(&self, film: &str) -> bool {
        self.background
            .as_ref()
            .is_some_and(|worker| worker.wait_expired(film))
    }

    /// An import worker has confirmed that this asset is committed to the store.
    pub fn stored_subtitle_saved(&mut self, film: &str, id: String) {
        if let Some(worker) = &mut self.background {
            worker.saved_asset(film, id);
        }
    }

    /// Discard the previous snapshot before applying a store removal.
    pub fn invalidate_snapshot(&mut self) {
        if let Some(worker) = &mut self.background {
            worker.invalidate();
        }
    }

    pub(super) fn cached_kept(&self, film: &str, id: &str) -> Option<bool> {
        self.background
            .as_ref()
            .map(|worker| worker.has_kept(film, id))
    }

    pub(super) fn reset_choices(&mut self) {
        self.unsaved.clear();
        self.written.clear();
        self.invalidate_snapshot();
    }

    #[must_use]
    pub fn choice(&self, film: &str) -> Option<Choice> {
        if let Some(worker) = &self.background {
            return worker.choice(film);
        }

        let file = self.file.as_deref();
        let films = file.and_then(|file| read_store(file, self.legacy.as_deref()).ok());
        let entry = films.as_ref().and_then(|films| films.get(film));
        let change = self.unsaved.get(film);
        let change = change
            .map(|it| it.holding(entry, self.written.get(film), file.and_then(cleared)))
            .filter(|it| it.latest().is_some());
        let Some(change) = change else {
            return entry.map(Choice::of_entry);
        };
        let mut entry = entry.cloned().unwrap_or_else(|| json!({"delay": 0.0}));
        change.apply(&mut entry);
        Some(Choice::of_entry(&entry))
    }

    /// The second subtitle that is kept for the film.
    pub(super) fn has_second(&self, film: Option<&str>) -> Option<(Pick, u8)> {
        self.choice(film?)?.of(Place::Second)
    }

    pub(super) fn keep_pick(&mut self, place: Place, film: &str, pick: Pick, rank: u8) {
        let known = self.choice(film).and_then(|it| it.of(place));
        if known != Some((pick.clone(), rank)) {
            let change = self.unsaved.entry(film.to_owned()).or_default();
            let kept = match place {
                Place::First => &mut change.pick,
                Place::Second => &mut change.second,
            };
            *kept = Some(((pick, rank), now()));
            self.save();
        }
    }

    /// `delays`: those that are not as before. `on`: what is on now, None
    /// where older players are to keep what they have. `at`: when the viewer did it.
    pub(super) fn keep_delays(
        &mut self,
        film: &str,
        mut delays: BTreeMap<String, Moved>,
        on: Option<On>,
        at: f64,
    ) {
        let known = self.choice(film).unwrap_or_default();
        let is_empty = known.delays.as_ref().is_none_or(BTreeMap::is_empty);
        let all = known.delays.unwrap_or_default();
        delays.retain(|name, moved| all.get(name).copied() != moved.now);
        let on = on.filter(|on| match on {
            On::Nothing(delay) => known.delay_of.is_some() || known.delay != *delay,
            // Without any delay it says nothing whose it would be.
            On::Track(_) if is_empty && delays.is_empty() => known.delay != 0.0,
            On::Track(name) => {
                let delay = all.get(name).copied().unwrap_or_default();
                known.delay_of.as_ref() != Some(name) || known.delay != delay
            }
        }
            || !delays.is_empty());
        if delays.is_empty() && on.is_none() {
            return;
        }
        let change = self.unsaved.entry(film.to_owned()).or_default();
        for (name, mut moved) in delays {
            if let Some((waiting, _)) = change.delays.get(&name) {
                moved.before = waiting.before;
                moved.is_own |= waiting.is_own;
            }
            change.delays.insert(name, (moved, at));
        }
        if let Some(on) = on {
            change.on = Some((on, at));
        }
        self.save();
    }

    /// The choices go only under the lock: another player that has just read the file would put its
    /// films back. It is taken before anything of the history is gone.
    pub fn lock_to_clear(&self) -> std::io::Result<LockToClear> {
        let Some(file) = self.file.as_deref() else {
            return Ok(LockToClear(None));
        };
        match lock(file, LOCK_TRIES_TO_CLEAR) {
            Ok(lock) => Ok(LockToClear(Some(lock))),
            // Where files cannot be locked none was ever written.
            Err(error)
                if error.kind() != std::io::ErrorKind::WouldBlock
                    && !file.exists()
                    && self.legacy.as_deref().is_none_or(|legacy| !legacy.exists()) =>
            {
                Ok(LockToClear(None))
            }
            Err(error) => Err(error),
        }
    }

    /// They go with the history, also from a file that could not be understood.
    pub fn clear(&mut self, lock: LockToClear) -> std::io::Result<()> {
        self.unsaved.clear();
        self.written.clear();
        let (Some(file), Some(lock)) = (self.file.as_deref(), lock.0) else {
            return Ok(());
        };
        clear_store(file, self.legacy.as_deref(), &lock, now())
    }

    pub(super) fn defer_clear(&mut self) -> std::io::Result<()> {
        if let Some(file) = self.file.as_deref() {
            let folder = history_clears(file);
            if let Some(parent) = folder.parent() {
                std::fs::create_dir_all(parent)?;
            }
            super::stored_subtitles::private_dir(&folder)?;
            super::stored_subtitles::stage(
                &folder.join(format!("{}.json", uuid::Uuid::new_v4())),
                now().to_string().as_bytes(),
                false,
            )?;
            self.on_storage_worker(|store| store.retry_history_clear());
        }
        Ok(())
    }

    fn retry_history_clear(&mut self) {
        let Some(file) = self.file.as_deref() else {
            return;
        };
        if let Err(error) = apply_history_clears(file, self.legacy.as_deref())
            && error.kind() != std::io::ErrorKind::WouldBlock
        {
            eprintln!("Subtitle history clear is pending: {error}");
        }
    }

    pub(super) fn has_unsaved(&self) -> bool {
        self.file.is_some() && !self.unsaved.is_empty()
    }

    pub(super) fn save(&mut self) {
        if let Some(worker) = &mut self.background {
            worker.save(std::mem::take(&mut self.unsaved));
            return;
        }
        let Some(file) = self.file.as_deref().filter(|_| !self.unsaved.is_empty()) else {
            return;
        };
        match write(
            file,
            self.legacy.as_deref(),
            &self.unsaved,
            &mut self.written,
            if self.try_write { 1 } else { LOCK_TRIES },
        ) {
            Ok(()) => self.unsaved.clear(),
            // They hold until the player quits, and the next write tries again.
            Err(error) => eprintln!("The chosen subtitles were not saved: {error}"),
        }
    }
}

fn history_clears(file: &Path) -> PathBuf {
    file.with_extension("json.history-clears")
}

fn history_clear_markers(file: &Path) -> std::io::Result<Vec<PathBuf>> {
    match std::fs::read_dir(history_clears(file)) {
        Ok(entries) => entries
            .map(|entry| entry.map(|entry| entry.path()))
            .filter(|path| {
                path.as_ref().map_or(true, |path| {
                    path.extension()
                        .is_some_and(|extension| extension == "json")
                })
            })
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

fn clear_store(
    file: &Path,
    legacy: Option<&Path>,
    mut lock: &File,
    at: f64,
) -> std::io::Result<()> {
    super::stored_subtitles::clear_files(file)?;
    for path in legacy.into_iter().chain([file]) {
        match std::fs::remove_file(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            other => other?,
        }
    }
    // Pending writes from any player that predate the clear must stay gone.
    let at = cleared(file).map_or(at, |previous| previous.max(at));
    lock.set_len(0)?;
    lock.rewind()?;
    lock.write_all(at.to_string().as_bytes())
}

fn finish_history_clears(file: &Path, legacy: Option<&Path>, lock: &File) -> std::io::Result<()> {
    let markers = history_clear_markers(file)?;
    let mut latest = None::<f64>;
    for path in &markers {
        let at = match std::fs::read_to_string(path)
            .ok()
            .and_then(|text| text.parse::<f64>().ok())
            .filter(|at| at.is_finite())
        {
            Some(at) => at,
            // A published marker records consent even if its timestamp was lost.
            None => {
                let modified = std::fs::metadata(path)?.modified()?;
                let seconds = modified.duration_since(UNIX_EPOCH).map_or_else(
                    |before_epoch| -before_epoch.duration().as_secs_f64(),
                    |since_epoch| since_epoch.as_secs_f64(),
                );
                seconds - EPOCH_OF_SWIFT
            }
        };
        latest = Some(latest.map_or(at, |previous| previous.max(at)));
    }
    if let Some(at) = latest {
        clear_store(file, legacy, lock, at)?;
        for path in markers {
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

fn apply_history_clears(file: &Path, legacy: Option<&Path>) -> std::io::Result<()> {
    if history_clear_markers(file)?.is_empty() {
        return Ok(());
    }
    let lock = lock(file, 1)?;
    finish_history_clears(file, legacy, &lock)
}

pub(super) fn read_store_locked(
    file: &Path,
    legacy: Option<&Path>,
    lock: &File,
) -> std::io::Result<Map<String, Value>> {
    finish_history_clears(file, legacy, lock)?;
    read_store(file, legacy)
}

pub(super) fn read_store(
    file: &Path,
    legacy: Option<&Path>,
) -> std::io::Result<Map<String, Value>> {
    if let Some(legacy) = legacy
        && !file.try_exists()?
        && cleared(file).is_none()
    {
        return match read(legacy) {
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => Ok(Map::new()),
            result => result,
        };
    }
    read(file)
}

fn unfamiliar(what: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, what)
}

/// The films of the file, none when there is no file. An error is a file to be left alone.
fn read(file: &Path) -> std::io::Result<Map<String, Value>> {
    let reader = match File::open(file) {
        Ok(reader) => reader,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(error) => return Err(error),
    };
    let mut text = Vec::new();
    reader.take(LARGEST_FILE + 1).read_to_end(&mut text)?;
    if text.len() as u64 > LARGEST_FILE {
        return Err(unfamiliar("the file is too large"));
    }
    if text.is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_slice(&text) {
        Ok(Value::Object(films)) if films.values().all(is_entry) => Ok(films),
        _ => Err(unfamiliar("the file is not one of this version")),
    }
}

/// The Mac app reads no entry without these two. What it has beside them may be newer.
fn is_entry(entry: &Value) -> bool {
    entry.is_object() && entry["used"].is_number() && entry["delay"].is_number()
}

fn rank_of(rank: &Value) -> u8 {
    let rank = rank.as_u64().filter(|rank| *rank <= 2);
    rank.map_or(0, |rank| rank as u8)
}

fn lock_file(file: &Path) -> PathBuf {
    file.with_extension("json.lock")
}

/// When a player last cleared the history.
fn cleared(file: &Path) -> Option<f64> {
    std::fs::read_to_string(lock_file(file)).ok()?.parse().ok()
}

/// The file itself is replaced by each write, so the lock is one beside it.
pub(super) fn lock(file: &Path, tries: u32) -> std::io::Result<File> {
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_file(file))?;
    for attempt in 1..=tries {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(TryLockError::WouldBlock) if attempt < tries => std::thread::sleep(LOCK_PAUSE),
            Err(TryLockError::WouldBlock) => break,
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
    Err(std::io::ErrorKind::WouldBlock.into())
}

fn write(
    file: &Path,
    legacy: Option<&Path>,
    changes: &BTreeMap<String, Change>,
    written: &mut BTreeMap<String, f64>,
    tries: u32,
) -> std::io::Result<()> {
    let lock = lock(file, tries)?;
    let mut films = read_store_locked(file, legacy, &lock)?;
    let cleared = cleared(file);
    let mut times = Vec::new();
    for (film, change) in changes {
        let before = films.get(film);
        let change = change.holding(before, written.get(film), cleared);
        let Some(used) = change.latest() else {
            continue;
        };
        // The newest choice of the film says how old the entry is, whatever is written last.
        let before = before.and_then(|entry| entry["used"].as_f64());
        let used = before
            .filter(|it| *it <= now())
            .map_or(used, |it| it.max(used));
        times.push((film.clone(), used));
        let entry = films
            .entry(film.as_str())
            .or_insert_with(|| json!({"delay": 0.0}));
        change.apply(entry);
        entry["used"] = used.into();
    }
    if times.is_empty() {
        return Ok(());
    }
    persist_bounded(file, &mut films, |key| {
        times.iter().any(|(film, _)| film == key)
    })?;
    written.extend(times);
    Ok(())
}

/// Keep open editions and entries being updated. The index is committed before removing
/// payloads so an interrupted eviction leaves only orphans for reconciliation.
pub(super) fn persist_bounded(
    file: &Path,
    films: &mut Map<String, Value>,
    protected: impl Fn(&str) -> bool,
) -> std::io::Result<()> {
    use super::stored_subtitles::{edition_is_open, remove_evicted_edition};

    let mut text = serde_json::to_vec(films)?;
    let mut evicted = Vec::new();
    while films.len() > LIMIT || text.len() as u64 > LARGEST_FILE {
        let used = |entry: &Value| entry["used"].as_f64().unwrap_or(f64::MIN);
        let oldest = films
            .iter()
            .filter(|(key, _)| !protected(key) && !edition_is_open(file, key))
            .min_by(|a, b| used(a.1).total_cmp(&used(b.1)))
            .map(|(key, _)| key.clone())
            .ok_or_else(|| unfamiliar("the subtitle store is full"))?;
        films.remove(&oldest);
        evicted.push(oldest);
        text = serde_json::to_vec(films)?;
    }
    persist(file, &text)?;
    for key in evicted {
        remove_evicted_edition(file, &key)?;
    }
    Ok(())
}

pub(super) fn persist_films(file: &Path, films: &Map<String, Value>) -> std::io::Result<()> {
    let text = serde_json::to_vec(films)?;
    if text.len() as u64 > LARGEST_FILE {
        return Err(unfamiliar("the file is too large"));
    }
    persist(file, &text)
}

fn persist(file: &Path, text: &[u8]) -> std::io::Result<()> {
    let folder = file.parent().unwrap_or(Path::new("."));
    // Only the user may read it: that is how a temporary file is made.
    let mut staged = tempfile::NamedTempFile::new_in(folder)?;
    staged.write_all(text)?;
    staged.as_file().sync_all()?;
    staged.persist(file).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sidecar(index: i32, language: &str) -> Pick {
        Pick::Sidecar {
            index,
            language: language.to_owned(),
        }
    }

    fn on_disk(file: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
    }

    /// As `JSONEncoder` of the Mac app writes a dictionary of its `Choice`.
    const OF_THE_MAC: &str = r#"{"a":{"used":820454400.5,"pick":{"sidecar":{"index":4,"language":"heb"}},"delay":-2.4},"b":{"delay":0,"pick":{"off":{}},"used":820454401},"c":{"pick":{"embedded":{"id":2,"language":"rus"}},"used":820454402,"delay":0},"d":{"pick":{"embedded":{"id":3}},"used":820454403,"delay":0},"e":{"used":820454404,"delay":1.5}}"#;

    #[test]
    fn an_old_mac_writer_cannot_replace_the_shared_store_or_revive_a_clear() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("jellyfin-subtitles.json");
        std::fs::write(&legacy, OF_THE_MAC).unwrap();
        let mut first = SubtitleChoices::isolated_from_legacy(legacy.clone());
        let mut second = SubtitleChoices::isolated_from_legacy(legacy.clone());
        assert_eq!(first.choice("a").unwrap().pick, Some(sidecar(4, "heb")));
        first.keep_pick(Place::First, "a", Pick::Off, 0);
        std::fs::write(&legacy, OF_THE_MAC).unwrap(); // unlocked legacy writer
        second.keep_pick(Place::Second, "b", sidecar(8, "eng"), 0);
        assert_eq!(first.choice("a").unwrap().pick, Some(Pick::Off));
        assert_eq!(first.choice("b").unwrap().second, Some(sidecar(8, "eng")));
        let lock = first.lock_to_clear().unwrap();
        first.clear(lock).unwrap();
        assert!(!legacy.exists());
        std::fs::write(&legacy, OF_THE_MAC).unwrap();
        assert!(second.choice("a").is_none());
    }

    #[test]
    fn an_unusable_legacy_store_does_not_prevent_saving_new_choices() {
        let bad_files = [
            b"{broken".to_vec(),
            vec![b' '; LARGEST_FILE as usize + 1],
            br#"{"a":{"used":1}}"#.to_vec(),
        ];
        for original in bad_files {
            let root = tempfile::tempdir().unwrap();
            let legacy = root.path().join("jellyfin-subtitles.json");
            std::fs::write(&legacy, &original).unwrap();
            let mut choices = SubtitleChoices::isolated_from_legacy(legacy.clone());
            choices.keep_pick(Place::First, "a", Pick::Off, 0);
            assert!(!choices.has_unsaved());
            assert_eq!(std::fs::read(&legacy).unwrap(), original);
            let restarted = SubtitleChoices::isolated_from_legacy(legacy);
            assert_eq!(restarted.choice("a").unwrap().pick, Some(Pick::Off));
        }
    }

    #[test]
    fn the_file_of_the_mac_app_is_read_and_written_as_it_is() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("jellyfin-subtitles.json");
        std::fs::write(&file, OF_THE_MAC).unwrap();
        let mut choices = SubtitleChoices::at(file.clone());
        let pick = |film: &str| choices.choice(film).unwrap().pick;
        assert_eq!(pick("a"), Some(sidecar(4, "heb")));
        assert_eq!(pick("b"), Some(Pick::Off));
        let embedded = |id, language: Option<&str>| Pick::Embedded {
            id,
            language: language.map(str::to_owned),
        };
        assert_eq!(pick("c"), Some(embedded(2, Some("rus"))));
        assert_eq!(pick("d"), Some(embedded(3, None)));
        assert_eq!(pick("e"), None);
        assert_eq!(choices.choice("a").unwrap().delay, -2.4);
        assert_eq!(choices.choice("e").unwrap().delay, 1.5);
        assert_eq!(choices.choice("f"), None);

        // Each kind is written as it was read, and the others stay as they are.
        let before = on_disk(&file);
        for film in ["a", "b", "c", "d"] {
            choices.keep_pick(
                Place::First,
                "new",
                choices.choice(film).unwrap().pick.unwrap(),
                0,
            );
            let after = on_disk(&file);
            assert_eq!(after["new"]["pick"], before[film]["pick"]);
            assert_eq!(after["new"]["delay"], 0.0);
            // A date between 2026 and 2100, counted as Swift does.
            let used = after["new"]["used"].as_f64().unwrap();
            assert!((788_918_400.0..3_124_137_600.0).contains(&used), "{used}");
            for other in ["a", "b", "c", "d", "e"] {
                assert_eq!(after[other], before[other]);
            }
        }
    }

    #[test]
    fn a_file_of_another_kind_is_left_alone_and_the_choice_holds_until_the_end() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("jellyfin-subtitles.json");
        let mut large = OF_THE_MAC.as_bytes().to_vec();
        large.resize(LARGEST_FILE as usize + 1, b' ');
        let files: [&[u8]; 8] = [
            b"{\"a\":{\"delay\"",
            b"[]",
            b"null",
            b"\xff\xfe",
            br#"{"version":2,"films":{"a":{"pick":{"off":{}}}}}"#,
            br#"{"metadata":{"version":2},"films":{"a":{"pick":{"off":{}}}}}"#,
            br#"{"a":{"used":"yesterday","delay":0}}"#,
            &large,
        ];
        for text in files {
            std::fs::write(&file, text).unwrap();
            let mut choices = SubtitleChoices::at(file.clone());
            assert_eq!(choices.choice("a"), None);
            choices.keep_pick(Place::First, "a", Pick::Off, 0);
            choices.keep_delays("a", BTreeMap::new(), Some(On::Nothing(1.0)), now());
            assert_eq!(choices.choice("a").unwrap().pick, Some(Pick::Off));
            assert_eq!(choices.choice("a").unwrap().delay, 1.0);
            assert_eq!(std::fs::read(&file).unwrap(), text);
            // It goes with the history all the same.
            choices
                .lock_to_clear()
                .and_then(|lock| choices.clear(lock))
                .unwrap();
            assert!(!file.exists());
            assert_eq!(choices.choice("a"), None);
        }
        // An empty one has nothing to lose.
        std::fs::write(&file, "").unwrap();
        SubtitleChoices::at(file.clone()).keep_pick(Place::First, "a", Pick::Off, 0);
        assert_eq!(on_disk(&file)["a"]["pick"], json!({"off": {}}));
    }

    #[test]
    fn what_a_newer_version_adds_to_an_entry_stays() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("jellyfin-subtitles.json");
        let newer = json!({
            "a": {"pick": {"off": {}}, "delay": 0.5, "used": 1.0, "second": {"index": 9}},
            "b": {"pick": {"generated": {"model": "x"}}, "delay": 2.0, "used": 2.0},
        });
        std::fs::write(&file, newer.to_string()).unwrap();
        let mut choices = SubtitleChoices::at(file.clone());
        let unknown = choices.choice("b").unwrap();
        assert_eq!((unknown.pick, unknown.delay), (None, 2.0));
        choices.keep_pick(Place::First, "a", sidecar(4, "heb"), 0);
        let after = on_disk(&file);
        assert_eq!(after["a"]["second"], newer["a"]["second"]);
        assert_eq!(after["a"]["delay"], 0.5);
        assert_eq!(after["b"], newer["b"]);
    }

    #[test]
    fn two_players_keep_the_films_of_each_other() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("data/jellyfin-subtitles.json");
        std::thread::scope(|scope| {
            for player in 0..4 {
                let file = file.clone();
                scope.spawn(move || {
                    let mut choices = SubtitleChoices::at(file);
                    for number in 0..25 {
                        choices.keep_pick(
                            Place::First,
                            &format!("{player}-{number}"),
                            Pick::Off,
                            0,
                        );
                    }
                    // What waited for the lock is written with the next choice.
                    let deadline = std::time::Instant::now() + Duration::from_secs(20);
                    while !choices.unsaved.is_empty() {
                        assert!(std::time::Instant::now() < deadline);
                        choices.save();
                    }
                });
            }
        });
        assert_eq!(on_disk(&file).as_object().unwrap().len(), 100);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_write_that_fails_leaves_the_file_and_is_made_up_for() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("jellyfin-subtitles.json");
        std::fs::write(&file, OF_THE_MAC).unwrap();
        let mut choices = SubtitleChoices::at(file.clone());
        let other = lock(&file, 1).unwrap();
        choices.keep_pick(Place::First, "mine", Pick::Off, 0);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), OF_THE_MAC);
        assert_eq!(choices.choice("mine").unwrap().pick, Some(Pick::Off));
        drop(other);
        choices.keep_delays("another", BTreeMap::new(), Some(On::Nothing(1.0)), now());
        let after = on_disk(&file);
        assert_eq!(after["mine"]["pick"], json!({"off": {}}));
        assert_eq!(after["another"]["delay"], 1.0);
        assert_eq!(after.as_object().unwrap().len(), 7);
    }

    #[test]
    fn a_choice_that_waited_gives_way_to_what_another_player_did_since() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("jellyfin-subtitles.json");
        let waiting = |films: [&str; 2]| {
            let mut choices = SubtitleChoices::at(file.clone());
            let held = lock(&file, 1).unwrap();
            for film in films {
                choices.keep_pick(Place::First, film, Pick::Off, 0);
                choices.keep_pick(Place::Second, film, sidecar(9, "eng"), 1);
                choices.keep_delays(film, BTreeMap::new(), Some(On::Nothing(1.0)), now());
            }
            drop(held);
            assert!(choices.has_unsaved());
            choices
        };
        let mut first = waiting(["a", "b"]);
        let chosen_at = first.unsaved["b"].latest().unwrap();
        let mut second = SubtitleChoices::at(file.clone());
        second.keep_pick(Place::First, "a", sidecar(4, "heb"), 0);
        assert_eq!(first.choice("a").unwrap().pick, Some(sidecar(4, "heb")));
        first.save();
        let after = on_disk(&file);
        assert_eq!(after["a"]["pick"], sidecar(4, "heb").to_json());
        assert_eq!(after["a"]["delay"], 0.0);
        assert_eq!(after["a"].get("second"), None, "it is as old as the first");
        assert_eq!(after["b"]["second"], sidecar(9, "eng").to_json());
        assert_eq!(after["b"]["secondRank"], 1);
        assert_eq!(after["b"]["pick"], json!({"off": {}}));
        assert_eq!(after["b"]["used"], chosen_at, "the time of the choice");

        // Another player clears the history, and one more film is chosen for afterwards.
        let mut first = waiting(["c", "d"]);
        second
            .lock_to_clear()
            .and_then(|lock| second.clear(lock))
            .unwrap();
        assert_eq!(first.choice("c"), None);
        first.save();
        assert!(!file.exists(), "nothing of it comes back");
        let mut first = waiting(["c", "d"]);
        second
            .lock_to_clear()
            .and_then(|lock| second.clear(lock))
            .unwrap();
        second.keep_pick(Place::First, "e", Pick::Off, 0);
        first.keep_pick(Place::First, "c", sidecar(7, "rus"), 0);
        let after = on_disk(&file);
        assert_eq!(after.as_object().unwrap().len(), 2, "{after}");
        assert_eq!(after["c"]["pick"], sidecar(7, "rus").to_json());
        assert_eq!(after["c"]["delay"], 0.0);
        assert_eq!(after["c"].get("second"), None);
    }

    #[test]
    fn a_time_that_is_still_to_come_does_not_stop_the_keeping() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("jellyfin-subtitles.json");
        let future = now() + 1e6;
        std::fs::write(&file, json!({"a":{"used":future,"delay":0}}).to_string()).unwrap();
        std::fs::write(lock_file(&file), future.to_string()).unwrap();
        SubtitleChoices::at(file.clone()).keep_pick(Place::First, "a", Pick::Off, 0);
        assert_eq!(on_disk(&file)["a"]["pick"], json!({"off": {}}));
    }

    #[test]
    fn while_another_player_writes_nothing_is_cleared() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("jellyfin-subtitles.json");
        std::fs::write(&file, OF_THE_MAC).unwrap();
        let mut choices = SubtitleChoices::at(file.clone());
        let other = lock(&file, 1).unwrap();
        assert!(
            choices
                .lock_to_clear()
                .and_then(|lock| choices.clear(lock))
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), OF_THE_MAC);
        drop(other);
        choices
            .lock_to_clear()
            .and_then(|lock| choices.clear(lock))
            .unwrap();
        assert!(!file.exists());
    }

    fn recover_clear_marker(contents: &[u8]) {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("jellyfin-subtitles.json");
        SubtitleChoices::at(file.clone()).keep_pick(Place::First, "old", Pick::Off, 0);

        let markers = history_clears(&file);
        std::fs::create_dir(&markers).unwrap();
        let path = markers.join("interrupted.json");
        let modified = SystemTime::now() - Duration::from_secs(60);
        let mut marker = File::create(&path).unwrap();
        marker.write_all(contents).unwrap();
        marker.set_modified(modified).unwrap();
        let modified = marker.metadata().unwrap().modified().unwrap();
        drop(marker);

        let mut reopened = SubtitleChoices::at(file.clone());
        let pick = sidecar(3, "eng");
        reopened.keep_pick(Place::First, "new", pick.clone(), 0);

        let saved = SubtitleChoices::at(file.clone());
        assert_eq!(
            saved.choice("new").and_then(|choice| choice.pick),
            Some(pick)
        );
        assert!(saved.choice("old").is_none());
        assert!(!path.exists());
        let at = modified.duration_since(UNIX_EPOCH).unwrap().as_secs_f64() - EPOCH_OF_SWIFT;
        assert_eq!(cleared(&file), Some(at));
    }

    #[test]
    fn an_empty_history_clear_marker_is_recovered() {
        recover_clear_marker(b"");
    }

    #[test]
    fn a_corrupt_history_clear_marker_is_recovered() {
        recover_clear_marker(b"not a timestamp \xff");
    }

    #[test]
    fn a_nan_history_clear_marker_is_recovered() {
        recover_clear_marker(b"NaN");
    }

    #[test]
    fn an_infinite_history_clear_marker_is_recovered() {
        recover_clear_marker(b"inf");
    }

    #[test]
    fn the_oldest_choices_make_room() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("jellyfin-subtitles.json");
        let films: Map<_, _> = (0..LIMIT)
            .map(|it| (it.to_string(), json!({"delay": 0, "used": it})))
            .collect();
        std::fs::write(&file, Value::Object(films).to_string()).unwrap();
        SubtitleChoices::at(file.clone()).keep_pick(Place::First, "new", Pick::Off, 0);
        let after = on_disk(&file);
        assert_eq!(after.as_object().unwrap().len(), LIMIT);
        assert!(after["0"].is_null() && after["1"].is_object() && after["new"].is_object());
    }
}
