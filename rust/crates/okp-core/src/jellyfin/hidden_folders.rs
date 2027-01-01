//! The folders that hide what is in them while adult content is off.
//!
//! A shelf or a search looks into every folder, and its rows say nothing of the folders above them.
//! So the server is asked once for all of its folders, on a thread of its own: no shelf and no film
//! waits for that. Shelves stay private until the first complete answer. A failed refresh keeps
//! the last complete answer. Rows are left out where they are given to the
//! viewer and stay on their shelves here, so a mistake can take nothing away for good.
//!
//! This belongs to one content policy of one account. A new policy has its own, and an answer to
//! the one before finds nobody who would use it.

use super::visibility::{labelled, names_hidden};
use super::{Failure, Server, field};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Folders in one reply. When they are more than a reply may have, half of them are asked for.
const PAGE: usize = 500;
const SMALLEST_PAGE: usize = 50;
const MAX_FOLDERS: usize = 65_536;
const MAX_TITLES: usize = 65_536;
const TYPES: [&str; 5] = ["Folder", "Series", "Season", "PhotoAlbum", "MusicArtist"];
/// A folder can be marked while the player is open.
const FRESH: Duration = Duration::from_secs(600);
const AGAIN: [Duration; 3] = [
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(600),
];

#[derive(Default)]
pub(super) struct HiddenFolders {
    /// Adult content is off. Otherwise nothing is hidden, and nobody is asked.
    filters: bool,
    state: Mutex<State>,
    settled: Condvar,
    /// The folder, the season and the series of each title that was listed.
    above: RwLock<HashMap<Uuid, [Option<Uuid>; 3]>>,
}

#[derive(Default)]
struct State {
    hidden: Arc<HashSet<Uuid>>,
    /// Short shelves and searches can prove individual titles when the first list failed.
    proven: HashSet<Uuid>,
    asks: bool,
    failures: usize,
    /// Not before this is the server asked again.
    due: Option<Instant>,
    /// The number of this set of hidden folders. Zero means no complete answer yet.
    set: u64,
}

/// How far the list is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Progress {
    Loading,
    Ready,
    /// The server did not tell. It may be asked again after this time.
    Later(Duration),
}

/// The server owes its answer until this is dropped, also when reading it panics.
struct Asking(Option<Arc<HiddenFolders>>);

impl Asking {
    fn learned(mut self, server: &Arc<Server>, hidden: HashSet<Uuid>) {
        if let Some(folders) = self.0.take() {
            let first = {
                let mut state = folders.state();
                let first = state.set == 0;
                state.learned(hidden);
                first
            };
            folders.settled.notify_all();
            if first {
                super::direct::saved::refresh_folder_titles(server, &folders);
            }
        }
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        if let Some(folders) = self.0.take() {
            folders.state().failed();
            folders.settled.notify_all();
        }
    }
}

impl State {
    fn waiting(&self) -> bool {
        self.set == 0 && (self.asks || self.failures > 0)
    }

    fn failed(&mut self) {
        let wait = AGAIN[self.failures.min(AGAIN.len() - 1)];
        self.asks = false;
        self.failures += 1;
        self.due = Some(Instant::now() + wait);
    }

    fn learned(&mut self, hidden: HashSet<Uuid>) {
        if self.set == 0 || *self.hidden != hidden {
            self.hidden = Arc::new(hidden);
            self.set += 1;
        }
        self.proven.clear();
        (self.asks, self.failures) = (false, 0);
        self.due = Some(Instant::now() + FRESH);
    }
}

fn uuid(row: &Value, key: &str) -> Option<Uuid> {
    let id = Uuid::parse_str(row[key].as_str()?).ok()?;
    (!id.is_nil()).then_some(id)
}

impl HiddenFolders {
    pub(super) fn filtering(filters: bool) -> Arc<Self> {
        Arc::new(Self {
            filters,
            ..Self::default()
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ask the server when its folders are not known, or not any more. The thread is never waited
    /// for, neither here nor when the player quits.
    pub(super) fn start(self: &Arc<Self>, server: &Arc<Server>) {
        {
            let mut state = self.state();
            if !self.filters || state.asks || state.due.is_some_and(|due| due > Instant::now()) {
                return;
            }
            state.asks = true;
        }
        let (asking, server) = (Asking(Some(Arc::clone(self))), Arc::clone(server));
        // Without a thread it counts as a server that does not tell.
        let _ = std::thread::Builder::new()
            .name("okp-jf-folders".to_owned())
            .spawn(move || {
                let hidden = asking.0.as_ref().map(|folders| read(&server, folders));
                if let Some(Ok(hidden)) = hidden {
                    asking.learned(&server, hidden);
                }
            });
    }

    pub(super) fn waiting(&self) -> bool {
        self.state().waiting()
    }

    pub(super) fn require_list_or_fallback(&self) -> Result<(), Failure> {
        let state = self.state();
        if state.waiting() && state.failures == 0 {
            return Err(Failure::FoldersLoading);
        }
        Ok(())
    }

    pub(super) fn needs_proof(&self) -> bool {
        let state = self.state();
        state.set == 0 && state.failures > 0
    }

    pub(super) fn prove(&self, item: Uuid) {
        let mut state = self.state();
        if state.waiting() && state.proven.len() < MAX_TITLES {
            state.proven.insert(item);
        }
    }

    /// Where this title was when the shelf was read, before the folder request failed.
    pub(super) fn location(&self, id: &str) -> Option<Value> {
        let item = Uuid::parse_str(id).ok()?;
        let parent = self
            .above
            .read()
            .ok()?
            .get(&item)
            .and_then(|above| above[0]);
        Some(serde_json::json!({"Id":item,"ParentId":parent}))
    }

    /// The phone retries by requesting the same page. Finish the check in that
    /// request's bounded turn so a successful retry can return the page itself.
    pub(super) fn retry_in_turn(self: &Arc<Self>, server: &Arc<Server>) -> Result<(), Failure> {
        {
            let mut state = self.state();
            if state.asks || state.failures == 0 || state.set != 0 {
                return Ok(());
            }
            state.asks = true;
        }
        let asking = Asking(Some(Arc::clone(self)));
        match read(server, self) {
            Ok(hidden) => asking.learned(server, hidden),
            Err(error @ (Failure::Expired | Failure::AccountClosed)) => return Err(error),
            Err(_) => {}
        }
        Ok(())
    }

    /// Wait up to `timeout` for an in-flight folder request to settle, without starting another.
    pub(super) fn wait_in_flight(&self, server: &Server, timeout: Duration) {
        if timeout.is_zero() {
            return;
        }
        let deadline = Instant::now() + timeout;
        let mut state = self.state();
        while state.asks && !server.closed() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            let slice = remaining.min(Duration::from_millis(100));
            let (next, _) = self
                .settled
                .wait_timeout(state, slice)
                .unwrap_or_else(|e| e.into_inner());
            state = next;
        }
    }

    /// Re-read the folder list in this bounded turn before an explicit Retry decides
    /// whether a previously hidden folder, season or series still hides a saved row.
    pub(super) fn refresh_in_turn(
        self: &Arc<Self>,
        server: &Arc<Server>,
        timeout: Duration,
    ) -> Result<(), Failure> {
        let already_asking = {
            let mut state = self.state();
            if !self.filters {
                return Ok(());
            }
            if state.asks {
                true
            } else {
                state.asks = true;
                false
            }
        };
        if already_asking {
            self.wait_in_flight(server, timeout);
            return Ok(());
        }
        let asking = Asking(Some(Arc::clone(self)));
        match read(server, self) {
            Ok(hidden) => asking.learned(server, hidden),
            Err(error @ (Failure::Expired | Failure::AccountClosed)) => return Err(error),
            Err(_) => {}
        }
        Ok(())
    }

    pub(super) fn retry(&self) {
        let mut state = self.state();
        if state.failures > 0 {
            state.due = None;
        }
    }

    pub(super) fn progress(&self) -> Progress {
        let state = self.state();
        if state.asks {
            return Progress::Loading;
        }
        match state.due.filter(|_| state.failures > 0) {
            Some(due) => Progress::Later(due.saturating_duration_since(Instant::now())),
            None => Progress::Ready,
        }
    }

    /// The number of the set that hides now. Whoever shows titles has to look again when it is
    /// another one than before. The first complete answer counts even when empty.
    pub(super) fn set(&self) -> u64 {
        self.state().set
    }

    #[cfg(test)]
    pub(super) fn ask_now(&self) {
        self.state().due = None;
    }

    pub(super) fn hides_some(&self) -> bool {
        !self.state().hidden.is_empty()
    }

    /// Remember where this title is, as the server says.
    pub(super) fn place(&self, row: &Value) {
        if !self.filters {
            return;
        }
        let Some(id) = uuid(row, "Id") else { return };
        let above = ["ParentId", "SeasonId", "SeriesId"].map(|key| uuid(row, key));
        // There is always room for what is hidden: its row says so only now.
        let hidden = self.hides_row(row);
        if let Ok(mut known) = self.above.write()
            && above.iter().any(Option::is_some)
            && (known.len() < MAX_TITLES
                || known.contains_key(&id)
                || hidden && known.len() < 2 * MAX_TITLES)
        {
            // Not every list says all of it.
            let before = known.entry(id).or_default();
            for (folder, before) in above.into_iter().zip(before) {
                *before = folder.or(*before);
            }
        }
    }

    /// Whether this row of the server, a title or a series, is in a hidden folder.
    pub(super) fn hides_row(&self, row: &Value) -> bool {
        let state = self.state();
        if state.waiting() {
            return !uuid(row, "Id").is_some_and(|id| state.proven.contains(&id));
        }
        let hidden = Arc::clone(&state.hidden);
        drop(state);
        !hidden.is_empty()
            && ["Id", "ParentId", "SeasonId", "SeriesId"]
                .iter()
                .any(|key| uuid(row, key).is_some_and(|id| hidden.contains(&id)))
    }

    /// The same for a title that was listed before.
    pub(super) fn hides(&self, id: &str) -> bool {
        let state = self.state();
        if state.waiting() {
            return !Uuid::parse_str(id).is_ok_and(|item| state.proven.contains(&item));
        }
        let hidden = Arc::clone(&state.hidden);
        drop(state);
        if hidden.is_empty() {
            return false;
        }
        let Ok(id) = Uuid::parse_str(id) else {
            return false;
        };
        let above = self.above.read().unwrap_or_else(|e| e.into_inner());
        let above = above.get(&id).copied().unwrap_or_default();
        above.iter().flatten().any(|folder| hidden.contains(folder))
    }
}

/// All folders or none: one page of them could lack the marked one.
fn read(server: &Server, asks: &Arc<HiddenFolders>) -> Result<HashSet<Uuid>, Failure> {
    let mut folders = HashMap::new();
    let (mut start, mut all, mut page) = (0, None, PAGE);
    loop {
        if server.closed() || !Arc::ptr_eq(server.visibility()?.folders(), asks) {
            return Err(Failure::InvalidRequest); // nobody would use it
        }
        let reply = server.get_short(
            "/Items",
            &[
                ("recursive", "true"),
                ("includeItemTypes", &TYPES.join(",")),
                ("fields", "Tags,Genres,CustomRating,ParentId"),
                ("collapseBoxSetItems", "false"),
                ("enableImages", "false"),
                ("enableUserData", "false"),
                ("sortBy", "SortName"),
                ("startIndex", &start.to_string()),
                ("limit", &page.to_string()),
            ],
        )?;
        let Some(reply) = reply else {
            page /= 2;
            if page < SMALLEST_PAGE {
                return Err(Failure::InvalidReply);
            }
            continue;
        };
        let reply: Value = serde_json::from_slice(&reply).map_err(|_| Failure::InvalidReply)?;
        let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
        let total = reply["TotalRecordCount"]
            .as_u64()
            .and_then(|total| usize::try_from(total).ok())
            .filter(|total| *total <= MAX_FOLDERS && start + rows.len() <= *total)
            .ok_or(Failure::InvalidReply)?;
        if *all.get_or_insert(total) != total {
            return Err(Failure::InvalidReply); // it changes right now
        }
        for row in rows {
            let id = uuid(row, "Id").ok_or(Failure::InvalidReply)?;
            let mark = match field(row, "Name")? {
                _ if labelled(row) => Mark::Label,
                name if names_hidden(name) => Mark::Name,
                _ => Mark::No,
            };
            // A folder that moves between two pages can be in both, and another one in neither.
            if !TYPES.contains(&field(row, "Type")?)
                || folders.insert(id, (uuid(row, "ParentId"), mark)).is_some()
            {
                return Err(Failure::InvalidReply);
            }
        }
        start += rows.len();
        if start >= total {
            break;
        }
        if rows.is_empty() {
            return Err(Failure::InvalidReply);
        }
    }
    Ok(hidden(&folders))
}

/// Why a folder hides what is in it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    No,
    Name,
    Label,
}

/// The marked folders and all that are below them. What is above a folder that is not in the list
/// is not known, and hides nothing. Such a folder is mostly the directory where a library is stored.
/// Browsing never shows it, only the library with a name of its own, so its name does not count.
fn hidden(folders: &HashMap<Uuid, (Option<Uuid>, Mark)>) -> HashSet<Uuid> {
    let mut known: HashMap<Uuid, bool> = HashMap::new();
    for &folder in folders.keys() {
        let (mut path, mut at) = (Vec::new(), Some(folder));
        let mut seen = HashSet::new();
        let hides = loop {
            let Some(id) = at else { break false };
            if let Some(&answer) = known.get(&id) {
                break answer;
            }
            let Some(&(parent, mark)) = folders.get(&id) else {
                break false;
            };
            if !seen.insert(id) {
                break false; // they are in each other
            }
            path.push(id);
            let inside = parent.is_some_and(|parent| folders.contains_key(&parent));
            if mark == Mark::Label || mark == Mark::Name && inside {
                break true;
            }
            at = parent;
        };
        known.extend(path.into_iter().map(|id| (id, hides)));
    }
    known.retain(|_, hides| *hides);
    known.into_keys().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marked_folder_hides_what_is_below_it_and_nothing_else() {
        let id = Uuid::from_u128;
        // 1 > 2 > 3 (marked) > 4 > 5, beside them 6; 8 and 9 are in each other, 10 in one unknown.
        // 12 and 13 have a name that hides, 12 in a folder and 13 in none that is known.
        let folders = HashMap::from([
            (id(1), (Some(id(77)), Mark::No)),
            (id(2), (Some(id(1)), Mark::No)),
            (id(3), (Some(id(2)), Mark::Label)),
            (id(4), (Some(id(3)), Mark::No)),
            (id(5), (Some(id(4)), Mark::No)),
            (id(6), (Some(id(2)), Mark::No)),
            (id(8), (Some(id(9)), Mark::No)),
            (id(9), (Some(id(8)), Mark::No)),
            (id(10), (Some(id(99)), Mark::No)),
            (id(11), (None, Mark::Label)),
            (id(12), (Some(id(6)), Mark::Name)),
            (id(13), (Some(id(77)), Mark::Name)),
            (id(14), (Some(id(13)), Mark::No)),
        ]);
        let expected = HashSet::from([id(3), id(4), id(5), id(11), id(12)]);
        assert_eq!(hidden(&folders), expected);
    }

    #[test]
    fn a_title_in_a_hidden_folder_is_remembered_also_when_there_are_too_many() {
        let folders = HiddenFolders::filtering(true);
        let hex = |n: u128| Uuid::from_u128(n).simple().to_string();
        let row = |n, folder| serde_json::json!({"Id":hex(n),"ParentId":hex(folder)});
        folders.state().learned(HashSet::from([Uuid::from_u128(7)]));
        for n in 0..=MAX_TITLES as u128 {
            folders.place(&row(0x10_0000 + n, 8));
        }
        assert_eq!(folders.above.read().unwrap().len(), MAX_TITLES);
        folders.place(&row(1, 7));
        folders.place(&row(2, 8));
        assert!(folders.hides(&hex(1)) && !folders.hides(&hex(2)));
        assert_eq!(folders.above.read().unwrap().len(), MAX_TITLES + 1);
    }

    #[test]
    fn a_list_that_fails_is_asked_for_later_and_later_and_changes_nothing() {
        let mut state = State::default();
        state.learned(HashSet::from([Uuid::from_u128(1)]));
        assert_eq!(state.set, 1);
        for wait in [30, 120, 600, 600] {
            state.asks = true;
            state.failed();
            let due = state.due.unwrap().saturating_duration_since(Instant::now());
            assert_eq!(due.as_secs_f64().ceil() as u64, wait);
            assert_eq!(state.hidden.len(), 1, "the last one is still good");
        }
        state.learned(HashSet::from([Uuid::from_u128(1)]));
        assert_eq!((state.set, state.failures), (1, 0), "it is the same set");
        state.learned(HashSet::new());
        assert_eq!(state.set, 2);
    }
}
