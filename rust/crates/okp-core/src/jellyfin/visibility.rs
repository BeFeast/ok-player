//! A visibility policy is scoped to a single authenticated catalogue. It is
//! a convenience for browsing, never a substitute for Jellyfin parental controls.
use super::{Failure, Server, field};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

const MAX_ROOTS: usize = 256;
const MAX_ENTRIES: usize = 65_536;
const MAX_PROBES: usize = 72;
const MAX_DEPTH: usize = 64;
const WORKERS: usize = 4;

#[derive(Default)]
pub(super) struct Visibility {
    show_adult: bool,
    filter_movie_posters: bool,
    closed: bool,
    roots: Vec<Value>,
    forbidden: HashSet<Uuid>,
    physical: HashSet<Uuid>,
    // Cached proofs never outlive this policy. Never hold a lock during I/O.
    // Some(root) proves a specific physical collection. None records denial.
    membership: RwLock<HashMap<Uuid, Option<Uuid>>>,
}

fn explicit(value: &str) -> bool {
    let text = value.trim();
    ["adult", "xxx", "nc-17", "erotica", "x", "pornography"]
        .iter()
        .any(|label| text.eq_ignore_ascii_case(label))
}

fn labelled(row: &Value) -> bool {
    ["Tags", "Genres"].iter().any(|key| {
        row[*key]
            .as_array()
            .is_some_and(|entries| entries.iter().filter_map(Value::as_str).any(explicit))
    }) || ["OfficialRating", "CustomRating"]
        .iter()
        .any(|key| row[*key].as_str().is_some_and(explicit))
}

fn id(row: &Value) -> Result<Uuid, Failure> {
    Uuid::parse_str(field(row, "Id")?)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or(Failure::InvalidReply)
}

fn root_text<'a>(row: &'a Value, key: &str) -> Result<&'a str, Failure> {
    let text = field(row, key)?.trim();
    if text.len() > 1024 || text.chars().any(char::is_control) {
        return Err(Failure::InvalidReply);
    }
    Ok(text)
}

impl Visibility {
    pub(super) fn closed() -> Self {
        Self {
            closed: true,
            ..Self::default()
        }
    }

    pub(super) fn load(
        server: &Server,
        show_adult: bool,
        private_libraries: Vec<String>,
        libraries: bool,
    ) -> Result<Self, Failure> {
        if private_libraries.len() > MAX_ROOTS {
            return Err(Failure::InvalidRequest);
        }
        let mut policy = Self {
            show_adult,
            filter_movie_posters: !show_adult,
            ..Self::default()
        };
        for raw in private_libraries {
            let root = Uuid::parse_str(&raw)
                .ok()
                .filter(|id| !id.is_nil())
                .ok_or(Failure::InvalidRequest)?;
            if !show_adult {
                policy.forbidden.insert(root);
            }
        }
        if show_adult && !libraries {
            return Ok(policy);
        }

        // Preserve the server order and project only display fields. Even a
        // later duplicate carrying a private label must hide the earlier row.
        let reply = server.get("/UserViews", &[("includeExternalContent", "false")])?;
        let views = reply["Items"]
            .as_array()
            .filter(|v| v.len() <= MAX_ROOTS)
            .ok_or(Failure::InvalidReply)?;
        if !show_adult {
            for view in views {
                if explicit(root_text(view, "Name")?) || labelled(view) {
                    policy.forbidden.insert(id(view)?);
                }
            }
        }
        let mut seen = HashSet::new();
        for view in views {
            let root = id(view)?;
            if policy.forbidden.contains(&root) {
                continue;
            }
            let kind = root_text(view, "Type")?;
            let collection = view["CollectionType"]
                .as_str()
                .filter(|s| s.len() <= 128 && !s.chars().any(char::is_control));
            // A virtual aggregate can be browsed, but never vouches for
            // membership. An album or playlist can span multiple libraries.
            let physical = kind == "CollectionFolder"
                && (view["CollectionType"].is_null()
                    || matches!(
                        collection,
                        Some(
                            "movies"
                                | "tvshows"
                                | "music"
                                | "musicvideos"
                                | "photos"
                                | "homevideos"
                                | "books"
                                | "audiobooks"
                                | "mixed"
                                | "unknown"
                                | "trailers"
                        )
                    ));
            if !seen.insert(root) {
                if !physical {
                    policy.physical.remove(&root);
                }
                continue;
            }
            if physical {
                policy.physical.insert(root);
            }
            policy.roots.push(json!({
                "Id":root.simple().to_string(), "Name":root_text(view, "Name")?,
                "Type":kind, "CollectionType":collection,
            }));
        }
        Ok(policy)
    }

    pub(super) fn roots(&self) -> &[Value] {
        &self.roots
    }

    /// A saved label can identify a hidden title even before playback asks
    /// the server for access. Bind labels to the same account and filter.
    pub(super) fn playlist_scope(&self, identity: &str) -> Option<String> {
        if self.closed {
            return None;
        }
        let mut denied = self.forbidden.iter().copied().collect::<Vec<_>>();
        denied.sort_unstable();
        let mut bytes = identity.as_bytes().to_vec();
        bytes.push(u8::from(self.show_adult));
        for root in denied {
            bytes.extend_from_slice(root.as_bytes());
        }
        Some(crate::sha256sums::sha256_hex(&bytes))
    }

    pub(super) fn physical_root(&self, row: &Value) -> bool {
        id(row).is_ok_and(|root| self.physical.contains(&root))
    }

    pub(super) fn restricted(&self) -> bool {
        self.closed || !self.forbidden.is_empty()
    }

    // Keep the title and playback available. An unrated film or an unknown
    // local rating is not enough to show unsolicited images on a shared screen.
    pub(super) fn permits_poster(&self, row: &Value) -> bool {
        if !self.filter_movie_posters || row["Type"] != "Movie" {
            return true;
        }
        let mut rated = false;
        for key in ["OfficialRating", "CustomRating"] {
            if row[key].is_null() {
                continue;
            }
            let Some(rating) = row[key].as_str() else {
                return false;
            };
            if rating.trim().is_empty() {
                continue;
            }
            if !matches!(
                rating.trim().to_ascii_uppercase().as_str(),
                "G" | "PG"
                    | "PG-13"
                    | "TV-Y"
                    | "TV-Y7"
                    | "TV-G"
                    | "TV-PG"
                    | "TV-14"
                    | "U"
                    | "12"
                    | "12A"
                    | "0+"
                    | "6+"
                    | "12+"
            ) {
                return false;
            }
            rated = true;
        }
        rated
    }

    fn eligible(&self, row: &Value) -> bool {
        let folder = row["IsFolder"] == true
            || matches!(row["Type"].as_str(), Some("Folder" | "MusicAlbum"));
        !self.closed
            && id(row).is_ok_and(|item| !self.forbidden.contains(&item))
            && (self.show_adult
                || !(labelled(row)
                    || folder && row["Name"].as_str().is_some_and(explicit)
                    || row["ParentId"]
                        .as_str()
                        .and_then(|raw| Uuid::parse_str(raw).ok())
                        .is_some_and(|parent| self.forbidden.contains(&parent))))
    }

    /// A direct listing cannot overturn an earlier ancestry rejection.
    pub(super) fn permits_child(&self, row: &Value) -> bool {
        self.eligible(row) && id(row).is_ok_and(|item| self.not_denied(item))
    }

    pub(super) fn not_denied(&self, item: Uuid) -> bool {
        !self.closed
            && !self.forbidden.contains(&item)
            && self
                .membership
                .read()
                .is_ok_and(|m| m.get(&item) != Some(&None))
    }

    /// Record the individual row, never an inherited grant for its contents.
    pub(super) fn remember_child(&self, row: &Value, root: Uuid) {
        if self.restricted()
            && self.permits_child(row)
            && self.physical.contains(&root)
            && !row["ParentId"].is_null()
            && let Ok(item) = id(row)
        {
            self.remember(item, Some(root));
        }
    }

    fn remember(&self, item: Uuid, root: Option<Uuid>) {
        if let Ok(mut membership) = self.membership.write() {
            if let Some(previous) = membership.get_mut(&item) {
                // A concurrent In Focus lookup can finish after this listing.
                if *previous != root {
                    *previous = None;
                }
            } else if membership.len() < MAX_ENTRIES {
                membership.insert(item, root);
            }
        }
    }

    pub(super) fn proven_root(&self, item: Uuid) -> Option<Uuid> {
        self.membership.read().ok()?.get(&item).copied().flatten()
    }

    pub(super) fn permits(&self, row: &Value) -> bool {
        if !self.restricted() {
            return self.show_adult || !labelled(row);
        }
        self.eligible(row) && id(row).is_ok_and(|item| self.proven_root(item).is_some())
    }

    /// Global queries and virtual folders can contain items from any library.
    /// Ask only about IDs on this page, never scan the contents of every root.
    pub(super) fn prepare(&self, server: &Server, rows: &[Value]) -> Result<(), Failure> {
        self.prepare_rows(server, rows)
    }

    pub(super) fn prepare_rows<'a>(
        &self,
        server: &Server,
        rows: impl IntoIterator<Item = &'a Value>,
    ) -> Result<(), Failure> {
        if !self.restricted() || self.physical.is_empty() {
            return Ok(());
        }
        let pending = {
            let known = self.membership.read().map_err(|_| Failure::Unavailable)?;
            let mut unique = HashSet::new();
            rows.into_iter()
                .filter(|row| self.eligible(row))
                .filter_map(|row| id(row).ok())
                .filter(|item| !known.contains_key(item) && unique.insert(*item))
                .take(MAX_PROBES.min(MAX_ENTRIES.saturating_sub(known.len())))
                .collect::<Vec<_>>()
        };
        if pending.len() <= WORKERS {
            for item in pending {
                self.check(server, item)?;
            }
            return Ok(());
        }
        let failed = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for chunk in pending.chunks(pending.len().div_ceil(WORKERS)) {
                let failed = &failed;
                workers.push(
                    std::thread::Builder::new()
                        .spawn_scoped(scope, move || -> Result<(), Failure> {
                            for &item in chunk {
                                if failed.load(Ordering::Acquire) {
                                    break;
                                }
                                if let Err(error) = self.check(server, item) {
                                    failed.store(true, Ordering::Release);
                                    return Err(error);
                                }
                            }
                            Ok(())
                        })
                        .map_err(|_| Failure::Unavailable)?,
                );
            }
            // A concurrent transport failure must not mask an expired login.
            let mut outcome = Ok(());
            for worker in workers {
                let result = worker.join().unwrap_or(Err(Failure::Unavailable));
                if outcome.is_ok() || matches!(result, Err(Failure::Expired)) {
                    outcome = result;
                }
            }
            outcome
        })
    }

    fn check(&self, server: &Server, item: Uuid) -> Result<(), Failure> {
        if server.stopped() || !std::ptr::eq(self, server.visibility()?.as_ref()) {
            return Err(Failure::InvalidRequest);
        }
        let path = format!("/Items/{}/Ancestors", item.simple());
        match server.get(&path, &[]) {
            Ok(reply) => self.remember(item, self.public_ancestry(item, &reply)),
            Err(Failure::Denied | Failure::InvalidReply) => self.remember(item, None),
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn public_ancestry(&self, item: Uuid, reply: &Value) -> Option<Uuid> {
        let chain = reply.as_array().filter(|rows| rows.len() <= MAX_DEPTH)?;
        let mut seen = HashSet::from([item]);
        let mut root = None;
        for row in chain {
            let parent = id(row).ok()?;
            if !seen.insert(parent)
                || !self.permits_child(row)
                || row["Name"].as_str().is_some_and(explicit)
            {
                return None;
            }
            if row["Type"] == "CollectionFolder" {
                if !self.physical.contains(&parent) || root.is_some() {
                    return None;
                }
                root = Some(parent);
            }
        }
        root
    }
}
