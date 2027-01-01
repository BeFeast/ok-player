//! What a shell has read of the shelves and folders, and what became of that on the server.
//!
//! The thread of the connection reads the new state and keeps the answers of the server. The request
//! `news` puts these answers through the code that lists a shelf or a folder, so a new title passes
//! the same checks as a listed one, and nobody waits for the server then.
use super::super::libraries::{self, Sort};
use super::super::server::{self, Server, Tape};
use super::super::viewing::Viewing;
use super::super::{Failure, PAGE_SIZE, hidden_folders, movies_by_ids, recent};
use super::{Change, lock};
use serde_json::Value;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use uuid::Uuid;

/// Rows in one answer when only their order is asked for.
const ORDER_PAGE: usize = 1000;
/// A longer list is read again by whoever wants it.
const LONGEST: usize = 8192;
/// So many new rows are put into a list. With more it is read again.
const MOST: usize = 4 * PAGE_SIZE;
/// How many times something new is taken for the film that one that was begun became.
const LOST: u8 = 20;
const FOLDERS_WAIT: Duration = Duration::from_secs(10);
/// How many times in a row the news wait for a title whose place the server could not tell. After
/// that the list is read again, and it leaves the title out as it does with any other.
const UNPLACED: u8 = 5;

pub(in crate::jellyfin) type Key = (Uuid, Uuid);

/// A row of the server, and how it looks: its name and its pictures in one number. Two of them are the
/// same when a card would not show the difference.
pub(in crate::jellyfin) type Row = (Uuid, u64);
type Looks = HashMap<Uuid, u64>;

/// None for a row without a number of its own.
pub(in crate::jellyfin) fn row(row: &Value) -> Option<Row> {
    let id = id(row, "Id").filter(|id| !id.is_nil())?;
    let mut look = DefaultHasher::new();
    for part in [
        &row["Name"],
        &row["ImageTags"]["Primary"],
        &row["ImageTags"]["Thumb"],
        &row["BackdropImageTags"][0],
    ] {
        part.as_str().hash(&mut look);
    }
    Some((id, look.finish()))
}

/// The new state of a list that was read.
pub(in crate::jellyfin) struct Patch {
    /// The rows of the part that was read, as the server orders them now.
    pub(in crate::jellyfin) order: Vec<Uuid>,
    pub(in crate::jellyfin) looks: Looks,
    /// Nothing follows after these.
    pub(in crate::jellyfin) whole: bool,
    /// New and changed rows, in the order of the list.
    pub(in crate::jellyfin) fresh: Vec<Uuid>,
    pub(in crate::jellyfin) tape: Tape,
}

pub(in crate::jellyfin) enum News {
    Patch(Patch),
    /// It has to be read again.
    Again,
}

/// A list that was read, from its start, as far as the shell has it.
#[derive(Default)]
struct List {
    /// The rows of the server, also those that are not shown.
    rows: Vec<Uuid>,
    /// How they looked when they were read. The server tells of a change once, and nobody may have
    /// listened then.
    looks: Looks,
    whole: bool,
    news: Option<News>,
    /// Which reading of it this is. What was found out for an earlier one does not fit.
    reading: u64,
}

/// Where a reading writes what it found out, for as long as that is wanted.
struct Desk<'a> {
    state: &'a Mutex<State>,
    turn: u64,
}

impl Desk<'_> {
    fn write(&self) -> Result<MutexGuard<'_, State>, Failure> {
        let state = lock(self.state);
        if state.turn == self.turn && server::is_wanted() {
            Ok(state)
        } else {
            Err(Failure::Unavailable)
        }
    }
}

/// What was found out about a list and is not taken yet. The next change is added to it.
enum Waits {
    Nothing,
    Again,
    Rows(Vec<Uuid>),
}

impl Waits {
    fn with(&self, change: &Change) -> Change {
        let mut change = change.clone();
        if let Self::Rows(rows) = self {
            change.updated.extend(rows);
        }
        change
    }
}

impl List {
    fn waits(&self) -> Waits {
        match &self.news {
            None => Waits::Nothing,
            Some(News::Again) => Waits::Again,
            Some(News::Patch(patch)) => {
                // One that went can be back by now, as another film under the same number.
                let here: HashSet<_> = patch.order.iter().collect();
                let went = self.rows.iter().filter(|row| !here.contains(row));
                Waits::Rows(patch.fresh.iter().chain(went).copied().collect())
            }
        }
    }

    fn begin(&mut self, reading: u64) {
        *self = Self {
            reading,
            ..Self::default()
        };
    }

    fn read(&mut self, rows: impl IntoIterator<Item = Row>, whole: bool, reading: u64) {
        for (row, look) in rows {
            // The shell has the first one of two.
            if let Entry::Vacant(new) = self.looks.entry(row) {
                new.insert(look);
                self.rows.push(row);
            }
        }
        self.whole = whole;
        self.reading = reading;
        if self.news.is_some() {
            // The pages before this one were moved by then.
            self.news = Some(News::Again);
        }
    }
}

#[derive(Default)]
struct Folder {
    list: List,
    sort: Option<Sort>,
    /// The rows that the shell has.
    shown: HashSet<Uuid>,
    /// Some rows could not be checked, and are shown later or never.
    unsure: bool,
    mark: u64,
}

#[derive(Default)]
struct State {
    /// Whether with details and with the newest films, and what was listed of both.
    recent: Option<((bool, bool), HashSet<Uuid>)>,
    home: Option<Tape>,
    /// Whether with details, and what is begun on the server.
    begun: Option<(bool, HashSet<Uuid>)>,
    begun_anew: Option<Tape>,
    /// One of these went, and what comes for it was not there yet. So many more times is it looked for.
    begun_lost: u8,
    /// So many times the place of a new title was not told.
    unplaced: u8,
    /// Which reading may write here. A later one, and a library that was closed, end the one before.
    turn: u64,
    /// Something is here that no shell was told of.
    owes: bool,
    gone: HashSet<Uuid>,
    /// Other folders are hidden than the shell knows of.
    hides_others: bool,
    /// The set of hidden folders that the shell was told of. Zero before the first one.
    told_set: u64,
    movies: Option<(bool, List)>,
    folders: HashMap<Key, Folder>,
    readings: u64,
}

impl State {
    fn reading(&mut self) -> u64 {
        self.readings += 1;
        self.readings
    }
}

/// Shared by the requests of one content policy and the thread that listens. Without a live shell
/// it stays empty.
#[derive(Clone, Default)]
pub(in crate::jellyfin) struct Lists(Option<Arc<Mutex<State>>>);

/// What a request can take.
#[derive(Default)]
pub(in crate::jellyfin) struct Ready {
    pub(in crate::jellyfin) home: Option<((bool, bool), Tape)>,
    /// What is begun, after one of these titles got another number.
    pub(in crate::jellyfin) begun: Option<(bool, Tape)>,
    pub(in crate::jellyfin) gone: HashSet<Uuid>,
    /// All that is shown is to be looked at again.
    pub(in crate::jellyfin) hides_others: bool,
    pub(in crate::jellyfin) movies: Option<(bool, News)>,
}

/// What a request can take for one folder.
pub(in crate::jellyfin) enum FolderNews {
    Nothing,
    Again,
    Patch {
        patch: Box<Patch>,
        sort: Option<Sort>,
        rows: Vec<Uuid>,
        shown: HashSet<Uuid>,
    },
}

fn id(row: &Value, key: &str) -> Option<Uuid> {
    Uuid::parse_str(row[key].as_str()?).ok()
}

impl Lists {
    pub(in crate::jellyfin) fn live() -> Self {
        Self(Some(Arc::default()))
    }

    fn state(&self) -> Option<MutexGuard<'_, State>> {
        self.0.as_deref().map(lock)
    }

    /// Not `whole`: a part did not come, and the shell keeps what it had of that.
    pub(in crate::jellyfin) fn read_recent(
        &self,
        how: (bool, bool),
        mut rows: HashSet<Uuid>,
        whole: bool,
    ) {
        if let Some(mut state) = self.state() {
            if let Some((_, before)) = state.recent.take().filter(|_| !whole) {
                rows.extend(before);
            }
            state.recent = Some((how, rows));
        }
    }

    /// Whether there is anything to tell. Asked once.
    pub(super) fn owes(&self) -> bool {
        self.state()
            .is_some_and(|mut state| std::mem::take(&mut state.owes))
    }

    /// A library was closed. What was read before that can name its titles. True when a shell has to
    /// read all films again.
    pub(in crate::jellyfin) fn forget_shelves(&self) -> bool {
        let Some(mut state) = self.state() else {
            return false;
        };
        (state.home, state.begun_anew) = (None, None);
        state.turn += 1; // what is being read right now may be from before as well
        let movies = state.movies.as_mut();
        movies.is_some_and(|(_, list)| !matches!(list.news.replace(News::Again), Some(News::Again)))
    }

    /// The shell knows by now which folders are hidden.
    pub(in crate::jellyfin) fn told_hidden(&self, set: u64) {
        if let Some(mut state) = self.state() {
            state.told_set = set;
        }
    }

    pub(in crate::jellyfin) fn read_begun(&self, browse: bool, page: &Value) {
        if let Some(mut state) = self.state() {
            let rows = page["items"].as_array().into_iter().flatten();
            state.begun = Some((browse, rows.filter_map(|row| id(row, "id")).collect()));
        }
    }

    /// One page of all films. `rows` are those of the server.
    pub(in crate::jellyfin) fn read_movies(&self, browse: bool, page: &Value, rows: &[Row]) {
        if let Some(mut state) = self.state() {
            let reading = state.reading();
            let (old, list) = state.movies.get_or_insert_default();
            if page["page"]["offset"] == 0 {
                list.begin(reading);
            }
            *old = browse;
            list.read(
                rows.iter().copied(),
                page["page"]["next"].is_null(),
                reading,
            );
        }
    }

    /// One page of a folder. The rows that the shell has already are taken out of `reply`, and it
    /// learns the number that the folder is right for.
    pub(in crate::jellyfin) fn read_folder(
        &self,
        key: Key,
        (offset, sort): (u32, Option<Sort>),
        rows: impl IntoIterator<Item = Row>,
        reply: &mut Value,
        number: u64,
    ) {
        let Some(mut state) = self.state() else {
            return;
        };
        let reading = state.reading();
        let known = state.folders.contains_key(&key);
        let folder = state.folders.entry(key).or_default();
        if offset == 0 {
            *folder = Folder::default();
            folder.sort = sort;
        }
        // The shell has rows before these that nobody here knows of.
        folder.unsure |= offset > 0 && !known;
        folder.unsure |= reply["missing"].is_string();
        folder.mark = number;
        folder
            .list
            .read(rows, reply["nextOffset"].is_null(), reading);
        if let Some(entries) = reply["entries"].as_array_mut() {
            entries.retain(|entry| id(entry, "id").is_none_or(|row| folder.shown.insert(row)));
        }
        reply["news"] = number.into();
    }

    /// Sets that could not be checked before are shown now.
    pub(in crate::jellyfin) fn read_sets(&self, key: Key, reply: &Value) {
        if let Some(mut state) = self.state()
            && let Some(folder) = state.folders.get_mut(&key)
        {
            let entries = reply["entries"].as_array().into_iter().flatten();
            folder.shown.extend(entries.filter_map(|row| id(row, "id")));
        }
    }

    pub(in crate::jellyfin) fn take(&self) -> Ready {
        let Some(mut state) = self.state() else {
            return Ready::default();
        };
        state.owes = false;
        let browse = state.begun.as_ref().is_some_and(|(browse, _)| *browse);
        let begun = state.begun_anew.take().map(|tape| (browse, tape));
        let how = state.recent.as_ref().map(|(how, _)| *how);
        let how = how.unwrap_or_default();
        let movies = state.movies.as_mut();
        let movies = movies.and_then(|(browse, list)| Some((*browse, list.news.take()?)));
        if let Some((_, news)) = &movies
            && let Some((_, list)) = state.movies.as_mut()
        {
            match news {
                News::Patch(patch) => {
                    list.rows.clone_from(&patch.order);
                    list.looks.clone_from(&patch.looks);
                    list.whole = patch.whole;
                }
                News::Again => state.movies = None,
            }
        }
        Ready {
            home: state.home.take().map(|tape| (how, tape)),
            begun,
            gone: std::mem::take(&mut state.gone),
            hides_others: std::mem::take(&mut state.hides_others),
            movies,
        }
    }

    /// What is new in a folder whose rows a shell has as they were at `since`.
    pub(in crate::jellyfin) fn take_folder(&self, key: Key, since: u64) -> FolderNews {
        let Some(mut state) = self.state() else {
            return FolderNews::Again;
        };
        let Some(folder) = state.folders.get_mut(&key).filter(|it| it.mark == since) else {
            return FolderNews::Again;
        };
        match folder.list.news.take() {
            None => FolderNews::Nothing,
            Some(News::Again) => {
                state.folders.remove(&key);
                FolderNews::Again
            }
            Some(News::Patch(patch)) => FolderNews::Patch {
                sort: folder.sort,
                rows: folder.list.rows.clone(),
                shown: folder.shown.clone(),
                patch: Box::new(patch),
            },
        }
    }

    /// The shell has the folder as it was at `number`. With `patched` it has these rows now, and
    /// without, a patch did not fit: then nothing is known of it.
    pub(in crate::jellyfin) fn gave_folder(
        &self,
        key: Key,
        number: u64,
        patched: Option<(Vec<Uuid>, Looks, bool, HashSet<Uuid>)>,
    ) {
        if let Some(mut state) = self.state() {
            let reading = state.reading();
            let Some(folder) = state.folders.get_mut(&key) else {
                return;
            };
            folder.mark = number;
            if let Some((rows, looks, whole, shown)) = patched {
                folder.list.rows = rows;
                folder.list.looks = looks;
                folder.list.whole = whole;
                folder.list.reading = reading;
                folder.shown = shown;
            }
        }
    }

    pub(in crate::jellyfin) fn forget_folder(&self, key: Key) {
        if let Some(mut state) = self.state() {
            state.folders.remove(&key);
        }
    }

    /// Read from the server what `change` did to the lists. True when a shell has to know.
    pub(super) fn refresh(&self, server: &Arc<Server>, change: &Change) -> Result<bool, Failure> {
        let Some(state) = &self.0 else {
            return Ok(false);
        };
        let turn = {
            let mut state = lock(state);
            state.turn += 1;
            state.turn
        };
        let desk = Desk { state, turn };
        let visibility = server.visibility()?;
        let waits_for_places = lock(state).unplaced < UNPLACED;
        if change.compare || !change.added.is_empty() || !change.updated.is_empty() {
            // A new film mostly comes in a new folder. In a marked one that is hidden as well, and
            // only a new list of the folders says so.
            let folders = visibility.folders();
            folders.wait_in_flight(server, FOLDERS_WAIT);
            folders.refresh_in_turn(server, FOLDERS_WAIT)?;
            if folders.progress() != hidden_folders::Progress::Ready {
                return Err(Failure::FoldersUnavailable);
            }
            // A reading that was given up can have learned of it, and told nobody.
            let mut state = desk.write()?;
            if folders.set() != state.told_set {
                (state.hides_others, state.owes) = (true, true);
            }
        }
        let hides_others = lock(state).hides_others;
        let mut told = hides_others;

        let home = {
            let state = lock(state);
            state.recent.as_ref().and_then(|(how, rows)| {
                let new = hides_others
                    || change.compare
                    || !change.added.is_empty()
                    || change.touches(rows);
                new.then_some(*how)
            })
        };
        if let Some((browse, films)) = home {
            let (page, tape) =
                server::record(|| recent(server, &visibility, browse, films, &Viewing::default()));
            let newest = page?;
            let rows = newest.ids();
            let (_, _) = (newest.titles?, newest.films.transpose()?);
            let mut state = desk.write()?;
            state.recent = Some(((browse, films), rows));
            (state.home, state.owes) = (Some(tape), true);
            told = true;
        }
        // A film whose file is replaced goes and comes back under another number, with its place.
        let begun = {
            let mut state = desk.write()?;
            state.gone.retain(|id| !change.added.contains(id));
            let begun = state.begun.as_ref().map(|(browse, rows)| {
                let lost = rows.iter().any(|row| change.removed.contains(row));
                (*browse, lost)
            });
            begun.and_then(|(browse, lost)| {
                // Until something came after it, and what is begun was read again since.
                if lost {
                    state.begun_lost = LOST;
                }
                let late = state.begun_lost > 0 && !change.added.is_empty();
                (lost || late || change.compare).then_some(browse)
            })
        };
        if let Some(browse) = begun {
            let nobody = Viewing::default();
            let (page, tape) = server::record(|| {
                super::super::catalogue(server, &visibility, None, true, None, browse, &nobody)
            });
            let (page, _) = page?;
            let rows = page["items"].as_array().into_iter().flatten();
            let rows: HashSet<_> = rows.filter_map(|row| id(row, "id")).collect();
            let mut state = desk.write()?;
            let before = state.begun.replace((browse, rows.clone()));
            let came = before.is_some_and(|(_, before)| !rows.is_subset(&before));
            if came {
                state.begun_lost = 0;
            } else if !change.added.is_empty() || change.compare {
                state.begun_lost = state.begun_lost.saturating_sub(1); // it was another film
            }
            (state.begun_anew, state.owes) = (Some(tape), true);
            told = true;
        }
        if !change.removed.is_empty() {
            let mut state = desk.write()?;
            let gone = change.removed.difference(&change.added);
            state.gone.extend(gone);
            state.owes = true;
            told |= state.recent.is_some();
        }

        let mut failed = None;
        match Self::refresh_movies(&desk, server, &visibility, change, waits_for_places) {
            Err(error @ Failure::AncestryRefused) => failed = Some(error),
            movies => told |= movies?,
        }

        let affected: Vec<_> = {
            let state = lock(state);
            let folders = state.folders.iter().filter(|((root, parent), folder)| {
                hides_others
                    || change.compare
                    || change.folders.contains(root)
                    || change.folders.contains(parent)
                    || change.touches(&folder.list.rows)
            });
            folders
                .map(|(key, folder)| {
                    let (list, sort) = (&folder.list, folder.sort);
                    let rows = (list.rows.clone(), list.looks.clone());
                    let unsure = folder.unsure || hides_others;
                    let waits = list.waits();
                    (*key, sort, rows, list.whole, list.reading, unsure, waits)
                })
                .collect()
        };
        for ((root, parent), sort, rows, whole, reading, unsure, waits) in affected {
            let news = if unsure || matches!(waits, Waits::Again) {
                Some(News::Again)
            } else {
                let order =
                    |start: usize, count| libraries::order(server, parent, sort, start, count);
                let fresh = |ids: &[Uuid]| {
                    let tape = libraries::warm(server, &visibility, (root, parent), sort, ids)?;
                    placed(&visibility, ids, tape, waits_for_places)
                };
                match compare((&rows.0, &rows.1), whole, &waits.with(change), order, fresh) {
                    // The library is closed to the account by now, or its order cannot be told: a
                    // playlist can have an entry twice. Reading it says so, and the others go on.
                    Err(Failure::Denied | Failure::NotListed | Failure::InvalidReply) => {
                        Some(News::Again)
                    }
                    // The others go on, and this one is asked for again.
                    Err(error) => {
                        failed = Some(error);
                        continue;
                    }
                    Ok(news) => news,
                }
            };
            let mut state = desk.write()?;
            let Some(folder) = state.folders.get_mut(&(root, parent)) else {
                continue;
            };
            let same = folder.list.reading == reading;
            let Some(news) = news else {
                if same {
                    folder.list.news = None; // what came is gone again
                }
                continue;
            };
            folder.list.news = Some(if same { news } else { News::Again });
            state.owes = true;
            told = true;
        }
        // Home left out a new title that it could not place.
        let mut new = change.added.iter().chain(&change.updated);
        if waits_for_places && new.any(|id| visibility.ancestry_unchecked(*id)) {
            failed.get_or_insert(Failure::AncestryRefused);
        }
        let unplaced = matches!(failed, Some(Failure::AncestryRefused));
        let mut state = desk.write()?;
        state.unplaced = if unplaced { state.unplaced + 1 } else { 0 };
        drop(state);
        failed.map_or(Ok(told), Err)
    }

    fn refresh_movies(
        desk: &Desk<'_>,
        server: &Server,
        visibility: &super::super::Visibility,
        change: &Change,
        waits_for_places: bool,
    ) -> Result<bool, Failure> {
        let (browse, rows, looks, whole, reading, waits) = {
            let state = desk.write()?;
            let Some((browse, list)) = &state.movies else {
                return Ok(false);
            };
            let waits = list.waits();
            let (rows, looks) = (list.rows.clone(), list.looks.clone());
            (*browse, rows, looks, list.whole, list.reading, waits)
        };
        if !change.compare && !change.touches(&rows) {
            let added: Vec<_> = change.added.iter().copied().collect();
            let mut films = false;
            for ids in added.chunks(PAGE_SIZE) {
                let page = movies_by_ids(server, ids, browse)?;
                films |= page["Items"]
                    .as_array()
                    .is_some_and(|rows| !rows.is_empty());
            }
            if !films {
                return Ok(false);
            }
        }
        let news = if whole && !matches!(waits, Waits::Again) {
            let order = |start: usize, count| super::super::movie_order(server, start, count);
            let fresh = |ids: &[Uuid]| {
                let (read, tape) = server::record(|| {
                    for ids in ids.chunks(PAGE_SIZE) {
                        let page = movies_by_ids(server, ids, browse)?;
                        let rows = page["Items"].as_array().ok_or(Failure::InvalidReply)?;
                        visibility.prepare(server, rows)?;
                    }
                    Ok(true)
                });
                read?;
                placed(visibility, ids, Some(tape), waits_for_places)
            };
            compare((&rows, &looks), whole, &waits.with(change), order, fresh)?
        } else {
            Some(News::Again) // the next page would leave out a film, or give one twice
        };
        let mut state = desk.write()?;
        let Some((_, list)) = &mut state.movies else {
            return Ok(false);
        };
        let same = list.reading == reading;
        let Some(news) = news else {
            if same {
                list.news = None;
            }
            return Ok(false);
        };
        list.news = Some(if same { news } else { News::Again });
        state.owes = true;
        Ok(true)
    }
}

/// `tape`, when the server said of each of these new rows where it is. Otherwise a list would leave one
/// out without a word, and nobody would ask again.
fn placed(
    visibility: &super::super::Visibility,
    ids: &[Uuid],
    tape: Option<Tape>,
    waits: bool,
) -> Result<Option<Tape>, Failure> {
    if visibility.folders().waiting() {
        return Err(Failure::FoldersUnavailable);
    }
    if !ids.iter().any(|id| visibility.ancestry_unchecked(*id)) {
        return Ok(tape);
    }
    if waits {
        return Err(Failure::AncestryRefused);
    }
    Ok(None)
}

/// What the server has now where `rows` were read, which looked like `looks`. `order` gives a part of the
/// list and its length, `fresh` reads new rows, unless they cannot be put in one by one.
fn compare(
    (rows, looks): (&[Uuid], &Looks),
    whole: bool,
    change: &Change,
    order: impl Fn(usize, usize) -> Result<(Vec<Row>, usize), Failure>,
    fresh: impl Fn(&[Uuid]) -> Result<Option<Tape>, Failure>,
) -> Result<Option<News>, Failure> {
    let known: HashSet<_> = rows.iter().copied().collect();
    let enough = rows.len() + change.added.len() + PAGE_SIZE;
    let (mut now, mut seen, mut total) = (Vec::new(), Looks::new(), usize::MAX);
    while now.len() < total && (whole || now.len() < enough) {
        let (part, all) = order(
            now.len(),
            ORDER_PAGE.min(if whole { ORDER_PAGE } else { enough }),
        )?;
        if all > LONGEST && whole {
            return Ok(Some(News::Again));
        }
        let before = now.len();
        for (row, look) in part {
            if let Entry::Vacant(new) = seen.entry(row) {
                new.insert(look);
                now.push(row);
            }
        }
        total = all;
        if now.len() == before && now.len() < total {
            return Err(Failure::InvalidReply); // it changes right now
        }
    }
    if !whole {
        // As far as the last row that was read before. The next page goes on from there.
        let Some(last) = now.iter().rposition(|row| known.contains(row)) else {
            return Ok(Some(News::Again));
        };
        for row in now.drain(last + 1..) {
            seen.remove(&row);
        }
    }
    let looks_new = |row: &Uuid| looks.get(row) != seen.get(row);
    let is_new = |row: &&Uuid| change.updated.contains(row) || looks_new(row);
    let new: Vec<_> = now.iter().filter(is_new).copied().collect();
    if new.is_empty() && now == rows {
        return Ok(None);
    }
    let taken: HashSet<_> = new.iter().copied().collect();
    let here: HashSet<_> = now.iter().copied().collect();
    let stay = rows
        .iter()
        .filter(|row| here.contains(row) && !taken.contains(row));
    if new.len() > MOST || !stay.eq(now.iter().filter(|row| !taken.contains(row))) {
        return Ok(Some(News::Again));
    }
    let tape = if new.is_empty() {
        Some(Tape::default())
    } else {
        fresh(&new)?
    };
    Ok(Some(tape.map_or(News::Again, |tape| {
        News::Patch(Patch {
            whole: now.len() >= total,
            order: now,
            looks: seen,
            fresh: new,
            tape,
        })
    })))
}
