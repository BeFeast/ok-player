use super::{
    CONFIRMATION, Failure, MAX_DEPTH, MAX_ENTRIES, Server, Visibility, WORKERS, explicit, field,
    id, turn_is_over,
};
use crate::jellyfin::server::in_probe_turn;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use uuid::Uuid;

/// Where a shelf or search found a row. Some item replies omit ParentId.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Place {
    Folder(Uuid),
    Title(Uuid),
}

impl Place {
    fn of(row: &Value) -> Option<Self> {
        uuid(row, "ParentId")
            .map(Self::Folder)
            .or_else(|| id(row).ok().map(Self::Title))
    }
}

/// A single budget and attempt per folder across the pages of a listing.
#[derive(Default)]
pub(in crate::jellyfin) struct FolderChecks {
    deadline: Option<Instant>,
    attempted: HashSet<Place>,
}

type Candidate = (Uuid, Place);
type Ancestry = (bool, HashMap<Place, bool>);

struct Group {
    above: Place,
    titles: Vec<Candidate>,
}

fn uuid(row: &Value, field: &str) -> Option<Uuid> {
    Uuid::parse_str(row[field].as_str()?)
        .ok()
        .filter(|id| !id.is_nil())
}

fn optional(reply: Result<Value, Failure>) -> Result<Option<Value>, Failure> {
    match reply {
        Ok(reply) => Ok(Some(reply)),
        Err(error @ (Failure::Expired | Failure::AccountClosed)) => Err(error),
        Err(_) => Ok(None),
    }
}

impl Visibility {
    pub(in crate::jellyfin) fn checks_folders(&self) -> bool {
        !self.show_adult && !self.restricted()
    }

    pub(in crate::jellyfin) fn prepare_found(
        &self,
        server: &Server,
        rows: &[Value],
    ) -> Result<(), Failure> {
        self.prepare_found_rows(server, rows.iter(), &mut FolderChecks::default())
    }

    pub(in crate::jellyfin) fn prepare_found_rows<'a>(
        &self,
        server: &Server,
        rows: impl Iterator<Item = &'a Value>,
        checks: &mut FolderChecks,
    ) -> Result<(), Failure> {
        if !self.checks_folders() {
            return self.prepare_rows(server, rows);
        }
        let mut want = HashSet::new();
        let mut pending = Vec::new();
        {
            let known = self.places.read().map_err(|_| Failure::Unavailable)?;
            for row in rows.filter(|row| self.permits_child(row)) {
                let (Ok(item), Some(place)) = (id(row), Place::of(row)) else {
                    continue;
                };
                if known.contains_key(&place) || !checks.attempted.insert(place) {
                    continue;
                }
                pending.push((item, place));
                if let Place::Folder(folder) = place {
                    want.insert(folder);
                    if row["Type"] == "Episode"
                        && let Some(show) = uuid(row, "SeriesId")
                        && !known.contains_key(&Place::Folder(show))
                    {
                        want.insert(show);
                    }
                }
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        let deadline = *checks
            .deadline
            .get_or_insert_with(|| Instant::now() + CONFIRMATION);
        in_probe_turn(deadline.saturating_duration_since(Instant::now()), || {
            self.prove_places(server, &pending, &want)
        })
    }

    fn prove_places(
        &self,
        server: &Server,
        pending: &[Candidate],
        want: &HashSet<Uuid>,
    ) -> Result<(), Failure> {
        let mut parents = HashMap::new();
        // Small lists can prove every requested folder with one Ancestors request each.
        let folders = pending
            .iter()
            .filter(|(_, place)| matches!(place, Place::Folder(_)))
            .count();
        if folders > WORKERS && !turn_is_over() {
            self.folder_links(server, want, &mut parents)?;
            // Some rows give a folder's id but do not name the show it belongs to.
            // Ask for those newly discovered folders together if they still fan out.
            let higher = {
                let known = self.places.read().map_err(|_| Failure::Unavailable)?;
                let targets = pending
                    .iter()
                    .map(|(_, place)| group_of(*place, &parents, &known))
                    .collect::<HashSet<_>>();
                if targets.len() > WORKERS {
                    targets
                        .into_iter()
                        .filter_map(|place| match place {
                            Place::Folder(folder)
                                if !want.contains(&folder) && !known.contains_key(&place) =>
                            {
                                Some(folder)
                            }
                            _ => None,
                        })
                        .collect()
                } else {
                    HashSet::new()
                }
            };
            if !higher.is_empty() && !turn_is_over() {
                self.folder_links(server, &higher, &mut parents)?;
            }
        }
        let mut groups: Vec<Group> = Vec::new();
        {
            let mut known = self.places.write().map_err(|_| Failure::Unavailable)?;
            for &(item, place) in pending {
                let above = group_of(place, &parents, &known);
                if let Some(&open) = known.get(&above) {
                    remember_path(&mut known, &parents, place, above, open);
                } else if let Some(group) = groups.iter_mut().find(|group| group.above == above) {
                    group.titles.push((item, place));
                } else {
                    groups.push(Group {
                        above,
                        titles: vec![(item, place)],
                    });
                }
            }
        }
        let group_refs: Vec<_> = groups.iter().collect();
        Self::probe(&group_refs, |group| {
            self.prove_group(server, group, &parents)
        })?;

        // If the server omitted a grouping folder from an otherwise usable reply,
        // only its representative was proven. Check the rest individually.
        let unproven = {
            let known = self.places.read().map_err(|_| Failure::Unavailable)?;
            groups
                .iter()
                .filter(|group| known.contains_key(&group.titles[0].1))
                .flat_map(|group| group.titles.iter().skip(1))
                .filter(|(_, place)| !known.contains_key(place))
                .copied()
                .collect::<Vec<_>>()
        };
        Self::probe(&unproven, |(item, place)| {
            if let Some((open, _)) = self.probe_ancestry(server, item)?
                && let Ok(mut known) = self.places.write()
            {
                remember(&mut known, place, open);
            }
            Ok(())
        })
    }

    fn prove_group(
        &self,
        server: &Server,
        group: &Group,
        parents: &HashMap<Uuid, Uuid>,
    ) -> Result<(), Failure> {
        let (item, place) = group.titles[0];
        if let Some((open, proof)) = self.probe_ancestry(server, item)?
            && let Ok(mut known) = self.places.write()
        {
            for (&folder, &open) in &proof {
                remember(&mut known, folder, open);
            }
            // The representative has a complete reply even if Jellyfin translated
            // a physical directory to a user-facing CollectionFolder.
            remember(&mut known, place, open);
            if let Some(&open) = proof.get(&group.above) {
                for &(_, sibling) in &group.titles[1..] {
                    remember_path(&mut known, parents, sibling, group.above, open);
                }
            }
        }
        Ok(())
    }

    fn probe_ancestry(&self, server: &Server, item: Uuid) -> Result<Option<Ancestry>, Failure> {
        if turn_is_over() {
            return Ok(None);
        }
        if server.stopped() || !std::ptr::eq(self, server.visibility()?.as_ref()) {
            return Err(Failure::InvalidRequest);
        }
        let path = format!("/Items/{}/Ancestors", item.simple());
        Ok(optional(server.get(&path, &[]))?.and_then(|reply| self.open_ancestry(item, &reply)))
    }

    fn folder_links(
        &self,
        server: &Server,
        want: &HashSet<Uuid>,
        parents: &mut HashMap<Uuid, Uuid>,
    ) -> Result<(), Failure> {
        let mut ids: Vec<_> = want.iter().map(|id| id.simple().to_string()).collect();
        ids.sort_unstable();
        let ids = ids.join(",");
        let reply = optional(server.get(
            "/Items",
            &[
                ("ids", &ids),
                ("fields", "ParentId,Tags,Genres,CustomRating"),
                ("enableImages", "false"),
                ("enableUserData", "false"),
                ("collapseBoxSetItems", "false"),
                ("limit", &want.len().to_string()),
            ],
        ))?;
        let Some(rows) = reply.as_ref().and_then(|reply| reply["Items"].as_array()) else {
            return Ok(());
        };
        let mut known = self.places.write().map_err(|_| Failure::Unavailable)?;
        let mut seen = HashSet::new();
        for row in rows {
            let (Ok(folder), Ok(name), Ok(kind)) =
                (id(row), field(row, "Name"), field(row, "Type"))
            else {
                continue;
            };
            if !want.contains(&folder)
                || !(row["IsFolder"] == true
                    || matches!(
                        kind,
                        "Folder" | "CollectionFolder" | "Season" | "Series" | "MusicAlbum"
                    ))
            {
                continue;
            }
            let unique = seen.insert(folder);
            if !unique {
                parents.remove(&folder);
            }
            if !self.permits_child(row) || explicit(name) {
                remember(&mut known, Place::Folder(folder), false);
            } else if unique
                && kind != "CollectionFolder"
                && let Some(parent) = uuid(row, "ParentId")
                && parent != folder
            {
                parents.insert(folder, parent);
            }
        }
        Ok(())
    }

    /// Whether the row itself and every folder above it can be shown.
    pub(in crate::jellyfin) fn permits_found(&self, row: &Value) -> bool {
        if !self.checks_folders() {
            return self.permits(row);
        }
        self.permits_child(row)
            && Place::of(row).is_some_and(|place| {
                self.places
                    .read()
                    .is_ok_and(|known| known.get(&place) == Some(&true))
            })
    }

    /// Return the proof for the item and the individual folders in the chain.
    /// Jellyfin returns the nearest parent first.
    fn open_ancestry(&self, item: Uuid, reply: &Value) -> Option<Ancestry> {
        let chain = reply.as_array().filter(|rows| rows.len() <= MAX_DEPTH)?;
        let mut seen = HashSet::from([item]);
        let mut library = false;
        let mut open = true;
        let mut collection_above = false;
        let mut proof = HashMap::new();
        for row in chain.iter().rev() {
            let folder = id(row).ok()?;
            if !seen.insert(folder) {
                return None;
            }
            let name = field(row, "Name").ok()?;
            let kind = field(row, "Type").ok()?;
            // GetAncestors substitutes the user-facing collection for a physical
            // parent. ParentId on the child identifies that same edge.
            if collection_above && let Some(physical) = uuid(row, "ParentId") {
                proof.insert(Place::Folder(physical), open);
            }
            collection_above = kind == "CollectionFolder";
            library |= collection_above;
            open &= self.permits_child(row) && !explicit(name);
            if library {
                proof.insert(Place::Folder(folder), open);
            }
        }
        library.then_some((open, proof))
    }
}

fn group_of(original: Place, parents: &HashMap<Uuid, Uuid>, known: &HashMap<Place, bool>) -> Place {
    let mut place = original;
    for _ in 0..MAX_DEPTH {
        let Place::Folder(folder) = place else {
            return place;
        };
        let Some(parent) = parents.get(&folder).filter(|_| !known.contains_key(&place)) else {
            return place;
        };
        place = Place::Folder(*parent);
    }
    original
}

fn remember_path(
    known: &mut HashMap<Place, bool>,
    parents: &HashMap<Uuid, Uuid>,
    mut child: Place,
    above: Place,
    open: bool,
) {
    while child != above {
        remember(known, child, open);
        let Place::Folder(folder) = child else { break };
        let Some(parent) = parents.get(&folder) else {
            break;
        };
        child = Place::Folder(*parent);
    }
}

fn remember(known: &mut HashMap<Place, bool>, place: Place, open: bool) {
    if let Some(previous) = known.get_mut(&place) {
        *previous &= open;
    } else if known.len() < MAX_ENTRIES {
        known.insert(place, open);
    }
}
