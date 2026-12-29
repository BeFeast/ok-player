//! The folders that hide what is in them while adult content is off.
//!
//! A shelf or a search looks into every folder, and its rows say nothing of the folders above them.
//! So the server is asked once for all of its folders, on a thread of its own: no shelf and no film
//! waits for that. Only the hidden ones are remembered. Until they are known, and whenever the
//! server does not tell, every row stays as it is. Rows are left out where they are given to the
//! viewer and stay on their shelves here, so a mistake can take nothing away for good.
//!
//! This belongs to one content policy of one account. A new policy has its own, and an answer to
//! the one before finds nobody who would use it.

use super::visibility::hides_inside;
use super::{Failure, Server, field};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// One reply may have 2 MB, and a folder takes up to half a kilobyte.
const PAGE: usize = 2000;
const MAX_FOLDERS: usize = 65_536;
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
    /// The folder, the season and the series of each title that was listed.
    above: RwLock<HashMap<Uuid, [Option<Uuid>; 3]>>,
}

#[derive(Default)]
struct State {
    hidden: Arc<HashSet<Uuid>>,
    asks: bool,
    failures: usize,
    /// Not before this is the server asked again.
    due: Option<Instant>,
    /// Counts the different sets of hidden folders, and the last one that shelves were filled for.
    set: u64,
    filled_for: u64,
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
    fn learned(mut self, hidden: HashSet<Uuid>) {
        if let Some(folders) = self.0.take() {
            folders.state().learned(hidden);
        }
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        if let Some(folders) = self.0.take() {
            folders.state().failed();
        }
    }
}

impl State {
    fn failed(&mut self) {
        let wait = AGAIN[self.failures.min(AGAIN.len() - 1)];
        self.asks = false;
        self.failures += 1;
        self.due = Some(Instant::now() + wait);
    }

    fn learned(&mut self, hidden: HashSet<Uuid>) {
        if *self.hidden != hidden {
            self.hidden = Arc::new(hidden);
            self.set += 1;
        }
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
                if let Ok(hidden) = read(&server) {
                    asking.learned(hidden);
                }
            });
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

    /// True once for each new set of hidden folders: what was read before it may have gaps now.
    pub(super) fn is_new(&self) -> bool {
        let mut state = self.state();
        let set = state.set;
        std::mem::replace(&mut state.filled_for, set) != set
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
        if let Ok(mut known) = self.above.write()
            && above.iter().any(Option::is_some)
            && (known.len() < MAX_FOLDERS || known.contains_key(&id))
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
        let hidden = Arc::clone(&self.state().hidden);
        !hidden.is_empty()
            && ["Id", "ParentId", "SeasonId", "SeriesId"]
                .iter()
                .any(|key| uuid(row, key).is_some_and(|id| hidden.contains(&id)))
    }

    /// The same for a title that was listed before.
    pub(super) fn hides(&self, id: &str) -> bool {
        let hidden = Arc::clone(&self.state().hidden);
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
fn read(server: &Server) -> Result<HashSet<Uuid>, Failure> {
    let mut folders = HashMap::new();
    let (mut start, mut all) = (0, None);
    loop {
        let reply = server.get(
            "/Items",
            &[
                ("recursive", "true"),
                ("includeItemTypes", "Folder,Series,Season,PhotoAlbum"),
                ("fields", "Tags,Genres,CustomRating,ParentId"),
                ("collapseBoxSetItems", "false"),
                ("enableImages", "false"),
                ("enableUserData", "false"),
                ("sortBy", "SortName"),
                ("startIndex", &start.to_string()),
                ("limit", &PAGE.to_string()),
            ],
        )?;
        let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
        let total = reply["TotalRecordCount"]
            .as_u64()
            .and_then(|total| usize::try_from(total).ok())
            .filter(|total| *total <= MAX_FOLDERS && rows.len() <= *total)
            .ok_or(Failure::InvalidReply)?;
        if *all.get_or_insert(total) != total {
            return Err(Failure::InvalidReply); // it changes right now
        }
        for row in rows {
            field(row, "Name")?;
            let id = uuid(row, "Id").ok_or(Failure::InvalidReply)?;
            folders.insert(id, (uuid(row, "ParentId"), hides_inside(row)));
        }
        start += rows.len();
        if start >= total {
            break;
        }
        if rows.is_empty() {
            return Err(Failure::InvalidReply);
        }
    }
    // Between two pages a folder can move from one to the other, and be in neither.
    if start > PAGE && folders.len() != start {
        return Err(Failure::InvalidReply);
    }
    Ok(hidden(&folders))
}

/// The marked folders and all that are below them. What is above a folder that is not in the list
/// is not known, and hides nothing.
fn hidden(folders: &HashMap<Uuid, (Option<Uuid>, bool)>) -> HashSet<Uuid> {
    let mut known: HashMap<Uuid, bool> = HashMap::new();
    for &folder in folders.keys() {
        let (mut path, mut at) = (Vec::new(), Some(folder));
        let mut seen = HashSet::new();
        let hides = loop {
            let Some(id) = at else { break false };
            if let Some(&answer) = known.get(&id) {
                break answer;
            }
            let Some(&(parent, marked)) = folders.get(&id) else {
                break false;
            };
            if !seen.insert(id) {
                break false; // they are in each other
            }
            path.push(id);
            if marked {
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
        let folders = HashMap::from([
            (id(1), (Some(id(77)), false)),
            (id(2), (Some(id(1)), false)),
            (id(3), (Some(id(2)), true)),
            (id(4), (Some(id(3)), false)),
            (id(5), (Some(id(4)), false)),
            (id(6), (Some(id(2)), false)),
            (id(8), (Some(id(9)), false)),
            (id(9), (Some(id(8)), false)),
            (id(10), (Some(id(99)), false)),
            (id(11), (None, true)),
        ]);
        let expected = HashSet::from([id(3), id(4), id(5), id(11)]);
        assert_eq!(hidden(&folders), expected);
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
