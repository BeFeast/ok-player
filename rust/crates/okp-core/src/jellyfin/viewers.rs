//! Whose the rows of a saved queue are (#1827).
//!
//! A row is saved with a playlist profile, which is one for each viewer and each choice of what the
//! library shows. After another choice the same viewer has another profile, and nothing in the row
//! says that it is still theirs. So the player remembers which viewer a profile belongs to, here and
//! beside the saved queue. Both are opaque keys: no name, no address and no title.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

const FILE: &str = "queue-resume-viewers.json";
/// More than one viewer has choices. A longer file is none of this player.
const MAX_BYTES: u64 = 256 * 1024;

fn known() -> MutexGuard<'static, HashMap<String, String>> {
    static KNOWN: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);
    KNOWN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Stand-ins for rows that are known to belong to somebody who is not signed in now.
fn rows_of_others() -> MutexGuard<'static, HashSet<String>> {
    static ROWS: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
    ROWS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn note(profile: &str, viewer: &str) {
    known().insert(profile.to_owned(), viewer.to_owned());
}

#[cfg(test)]
pub(super) fn simulate_restart(profile: &str) {
    known().remove(profile);
}

/// None when nobody has said whose it is, as for a queue of an earlier version.
pub(super) fn viewer_of(profile: &str) -> Option<String> {
    known().get(profile).cloned()
}

/// Both scopes must have authenticated ownership before a saved row can change scopes.
pub(crate) fn same_viewer(profile: &str, other: &str) -> bool {
    let known = known();
    known
        .get(profile)
        .is_some_and(|viewer| known.get(other) == Some(viewer))
}

pub(super) fn note_row_of_another(location: &str) {
    rows_of_others().insert(location.to_owned());
}

/// Whether the row belongs to another viewer than the one who is signed in. Not known is no.
pub fn is_row_of_another_viewer(location: &str) -> bool {
    rows_of_others().contains(location)
}

fn is_key(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Write beside the saved queue whose these profiles are. Without any, the file goes.
pub fn save_viewers<'a>(
    config_dir: &Path,
    profiles: impl Iterator<Item = &'a str>,
) -> io::Result<()> {
    let of: BTreeMap<_, _> = {
        let known = known();
        let pairs = profiles.filter_map(|it| Some((it.to_owned(), known.get(it)?.clone())));
        pairs.collect()
    };
    if of.is_empty() {
        return forget_viewers(config_dir);
    }
    let path = config_dir.join(FILE);
    let fresh = path.with_extension("json.tmp");
    fs::write(&fresh, serde_json::to_vec(&of)?)?;
    fs::rename(&fresh, &path)
}

/// The same beside what is written there already.
pub fn add_viewers<'a>(
    config_dir: &Path,
    profiles: impl Iterator<Item = &'a str>,
) -> io::Result<()> {
    learn_viewers(config_dir);
    let mut all: Vec<_> = saved(config_dir).into_keys().collect();
    all.extend(profiles.map(str::to_owned));
    save_viewers(config_dir, all.iter().map(String::as_str))
}

pub fn forget_viewers(config_dir: &Path) -> io::Result<()> {
    match fs::remove_file(config_dir.join(FILE)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Read what the last run has written. What this run knows by itself stays.
pub fn learn_viewers(config_dir: &Path) {
    let of = saved(config_dir);
    let mut known = known();
    for (profile, viewer) in of {
        if is_key(&profile) && is_key(&viewer) {
            known.entry(profile).or_insert(viewer);
        }
    }
}

fn saved(config_dir: &Path) -> BTreeMap<String, String> {
    let path = config_dir.join(FILE);
    if fs::metadata(&path).is_ok_and(|found| found.len() > MAX_BYTES) {
        return BTreeMap::new();
    }
    let read = fs::read(&path).ok();
    read.and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whose_a_profile_is_goes_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let [profile, viewer, unknown] = ["a1", "b2", "c3"].map(|it| it.repeat(32));
        let write = |text: &str| fs::write(dir.path().join(FILE), text).unwrap();
        for broken in ["", "[]", "{\"a\":1}", "{\"name\":\"Viewer\"}"] {
            write(broken);
            learn_viewers(dir.path());
        }
        assert_eq!(viewer_of("name"), None);
        write(&format!("{{\"{profile}\":\"{viewer}\"}}"));
        learn_viewers(dir.path());
        assert_eq!(viewer_of(&profile).as_ref(), Some(&viewer));
        assert_eq!(viewer_of(&unknown), None);

        // Only what the queue needs is written, and nothing is left without a queue.
        let profiles = [&*profile, &*unknown];
        save_viewers(dir.path(), profiles.into_iter()).unwrap();
        let written = fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert_eq!(written, format!("{{\"{profile}\":\"{viewer}\"}}"));
        let other = "d4".repeat(32);
        note(&other, &viewer);
        add_viewers(dir.path(), [&*other].into_iter()).unwrap();
        let written = fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert!(written.contains(&profile) && written.contains(&other));
        save_viewers(dir.path(), std::iter::empty()).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
