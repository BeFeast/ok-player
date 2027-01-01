//! A visibility policy is scoped to a single authenticated catalogue. It is
//! a convenience for browsing, never a substitute for Jellyfin parental controls.
use super::hidden_folders::HiddenFolders;
use super::{Failure, Server, end_turn, field, in_turn, turn_is_over, turn_left};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

const MAX_ROOTS: usize = 256;
const MAX_ENTRIES: usize = 65_536;
const MAX_PROBES: usize = 72;
const MAX_DEPTH: usize = 64;
const WORKERS: usize = 4;
/// How long a list waits for its titles to be confirmed one by one.
const CONFIRMATION: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct Visibility {
    show_adult: bool,
    filter_movie_posters: bool,
    closed: bool,
    /// Every library the viewer can choose from, when only the chosen ones are shown.
    choices: Option<Vec<Value>>,
    roots: Vec<Value>,
    forbidden: HashSet<Uuid>,
    /// Collections views omitted from the library selection, without an explicit denial.
    unselected_collections: HashSet<Uuid>,
    physical: HashSet<Uuid>,
    // Cached proofs never outlive this policy. Never hold a lock during I/O.
    // Some(root) proves a specific physical collection. None records denial.
    membership: RwLock<HashMap<Uuid, Option<Uuid>>>,
    // Unlike invalid ancestry, a server 404 may change when a library reopens.
    absent: RwLock<HashSet<Uuid>>,
    confirmed: RwLock<Confirmed>,
    /// Titles whose last ancestry check got a 500. They are not shown now,
    /// but nothing about them is cached as hidden: the next request asks again.
    unchecked: RwLock<HashSet<Uuid>>,
    /// Whether browsing would get to what is in this place, when no whole library is hidden.
    places: RwLock<Places>,
    /// The same for what a shelf lists, which is asked about once and without waiting.
    folders: Arc<HiddenFolders>,
}

/// Where a search found something: in this folder, or somewhere above this title.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Place {
    Folder(Uuid),
    Title(Uuid),
}

/// Learned while this set of hidden folders applied. With another one the marks are others.
#[derive(Default)]
struct Places {
    set: u64,
    open: HashMap<Place, bool>,
}

impl Place {
    fn of(row: &Value) -> Option<Self> {
        let parent = row["ParentId"]
            .as_str()
            .and_then(|raw| Uuid::parse_str(raw).ok())
            .filter(|parent| !parent.is_nil());
        parent
            .map(Self::Folder)
            .or_else(|| id(row).ok().map(Self::Title))
    }
}

#[derive(Default)]
struct Confirmed {
    policy: Value,
    titles: HashMap<Uuid, TitleAccess>,
}

#[derive(Clone, Copy)]
enum TitleAccess {
    Listed,
    Missing(Instant),
}

fn explicit(value: &str) -> bool {
    let text = value.trim();
    ["adult", "xxx", "nc-17", "erotica", "x", "pornography"]
        .iter()
        .any(|label| text.eq_ignore_ascii_case(label))
}

pub(super) fn labelled(row: &Value) -> bool {
    ["Tags", "Genres"].iter().any(|key| {
        row[*key]
            .as_array()
            .is_some_and(|entries| entries.iter().filter_map(Value::as_str).any(explicit))
    }) || ["OfficialRating", "CustomRating"]
        .iter()
        .any(|key| row[*key].as_str().is_some_and(explicit))
}

/// A virtual aggregate can be browsed, but never vouches for membership. An album or playlist can
/// span multiple libraries.
fn is_physical(kind: &str, collection: Option<&str>, untyped: bool) -> bool {
    kind == "CollectionFolder"
        && (untyped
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
            ))
}

/// Whether a folder of this name hides the titles in it from shelves and searches. Browsing also hides
/// a folder that is named just X. That is a letter as well, and the films kept under it were always
/// listed, so the name alone does not hide them.
pub(super) fn names_hidden(folder: &str) -> bool {
    explicit(folder) && !folder.trim().eq_ignore_ascii_case("x")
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
        allowed_libraries: Option<Vec<String>>,
        libraries: bool,
    ) -> Result<Self, Failure> {
        if private_libraries.len() > MAX_ROOTS
            || allowed_libraries
                .as_ref()
                .is_some_and(|chosen| show_adult || chosen.len() > MAX_ROOTS)
        {
            return Err(Failure::InvalidRequest);
        }
        let allowed = allowed_libraries
            .map(|chosen| {
                let chosen = chosen.iter().map(|raw| Uuid::parse_str(raw));
                chosen
                    .collect::<Result<HashSet<_>, _>>()
                    .map_err(|_| Failure::InvalidRequest)
            })
            .transpose()?;
        let mut policy = Self {
            show_adult,
            filter_movie_posters: !show_adult,
            folders: HiddenFolders::filtering(!show_adult),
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
        if let Some(allowed) = &allowed {
            // One that is new on the server is offered here, and hidden until it is chosen.
            let mut choices = Vec::new();
            let mut listed = HashSet::new();
            for view in views {
                let root = id(view)?;
                if policy.forbidden.contains(&root) || !listed.insert(root) {
                    continue;
                }
                // Collections filter their members individually, including on a video-only device.
                let collection = view["CollectionType"].as_str();
                let own_folder = matches!(collection, Some("movies" | "tvshows" | "boxsets"));
                let kind = view["Type"].as_str().unwrap_or("");
                if !own_folder
                    && !(super::libraries::holds_videos(collection)
                        && is_physical(kind, collection, view["CollectionType"].is_null()))
                {
                    continue;
                }
                if kind == "CollectionFolder"
                    && collection == Some("boxsets")
                    && !allowed.contains(&root)
                {
                    policy.unselected_collections.insert(root);
                }
                choices.push(json!({
                    "id":root.simple().to_string(), "title":root_text(view, "Name")?,
                    "collection":view["CollectionType"].as_str(), "shown":allowed.contains(&root),
                }));
            }
            policy
                .forbidden
                .extend(listed.into_iter().filter(|root| !allowed.contains(root)));
            policy.choices = Some(choices);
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
            let physical = is_physical(kind, collection, view["CollectionType"].is_null());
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

    pub(super) fn folders(&self) -> &Arc<HiddenFolders> {
        &self.folders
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

    /// Whether a phone gets this library. Collections prove visibility before naming each set.
    pub(super) fn can_list(&self, root: Uuid) -> bool {
        self.physical.contains(&root)
            || self.roots.iter().any(|view| {
                id(view).is_ok_and(|view| view == root)
                    && (self.shows_all()
                        || matches!(
                            view["CollectionType"].as_str(),
                            Some("movies" | "tvshows" | "boxsets")
                        ))
            })
    }

    /// Whether a title needs a proof of its library. Where only chosen libraries are shown it
    /// always does: another one can appear on the server at any time.
    pub(super) fn restricted(&self) -> bool {
        self.closed || self.choices.is_some() || !self.forbidden.is_empty()
    }

    pub(super) fn choices(&self) -> Option<&[Value]> {
        self.choices.as_deref()
    }

    /// Nothing the server lists is hidden from the viewer.
    pub(super) fn shows_all(&self) -> bool {
        self.show_adult && !self.restricted()
    }

    pub(super) const ANCESTOR_PROBES: usize = MAX_PROBES;
    pub(super) const ANCESTOR_TURN: Duration = CONFIRMATION;

    pub(super) fn has_physical_roots(&self) -> bool {
        !self.physical.is_empty()
    }

    pub(super) fn cached_ancestry(&self, item: Uuid, row: &Value, set: u64) -> Option<bool> {
        if self.restricted() {
            return self.membership.read().ok()?.get(&item).map(Option::is_some);
        }
        let place = Place::of(row)?;
        let known = self.places.read().ok()?;
        if known.set == set {
            known.open.get(&place).copied()
        } else {
            None
        }
    }

    /// Validate `reply` from `/Items/{item}/Ancestors` and cache the verdict for this policy/set.
    pub(super) fn record_ancestry(
        &self,
        item: Uuid,
        row: &Value,
        set: u64,
        reply: &Value,
        overwrite: bool,
    ) -> Result<bool, Failure> {
        let chain = reply
            .as_array()
            .filter(|rows| (1..=MAX_DEPTH).contains(&rows.len()))
            .ok_or(Failure::InvalidReply)?;
        let mut seen = HashSet::from([item]);
        let mut roots = 0usize;
        for entry in chain {
            let above = id(entry)?;
            if !seen.insert(above) {
                return Err(Failure::InvalidReply);
            }
            if entry["Type"] == "CollectionFolder" {
                roots += 1;
            }
        }
        if roots != 1 {
            return Err(Failure::InvalidReply);
        }
        self.clear_unchecked(item);
        if self.restricted() {
            let root = self.public_ancestry(item, reply);
            if overwrite {
                if let Ok(mut membership) = self.membership.write()
                    && (membership.len() < MAX_ENTRIES || membership.contains_key(&item))
                {
                    membership.insert(item, root);
                }
            } else {
                self.remember(item, root);
            }
            return Ok(root.is_some());
        }
        let open = self.open_ancestry(item, reply);
        if let Some(place) = Place::of(row)
            && let Ok(mut known) = self.places.write()
        {
            if known.set != set {
                *known = Places {
                    set,
                    open: HashMap::new(),
                };
            }
            if known.open.len() < MAX_ENTRIES || known.open.contains_key(&place) {
                known.open.insert(place, open);
            }
        }
        Ok(open)
    }

    pub(super) fn record_absent_item(&self, item: Uuid) {
        if self.restricted() {
            self.remember(item, None);
            if let Ok(mut absent) = self.absent.write()
                && absent.len() < MAX_ENTRIES
            {
                absent.insert(item);
            }
        }
    }

    /// Whether `row` itself fails the content policy (closed policy, forbidden item ID,
    /// or adult label/name on the row itself), independent of its `ParentId`.
    pub(super) fn refuses_row_itself(&self, row: &Value) -> bool {
        let folder = row["IsFolder"] == true
            || matches!(row["Type"].as_str(), Some("Folder" | "MusicAlbum"));
        let hidden_name = folder && row["Name"].as_str().is_some_and(explicit);
        self.closed
            || !id(row).is_ok_and(|item| !self.forbidden.contains(&item))
            || (!self.show_adult && (labelled(row) || hidden_name))
    }

    // Keep posters visible for ordinary cinema (including R-rated and unrated
    // films) while still hiding artwork for explicitly adult-labelled titles.
    pub(super) fn permits_poster(&self, row: &Value) -> bool {
        if !self.filter_movie_posters || row["Type"] != "Movie" {
            return true;
        }
        !labelled(row)
    }

    pub(super) fn eligible(&self, row: &Value) -> bool {
        !self.closed
            && id(row).is_ok_and(|item| !self.forbidden.contains(&item))
            && self.eligible_content(row, false)
            && !self.parent_forbidden(row, false)
    }

    fn eligible_content(&self, row: &Value, ancestor: bool) -> bool {
        let folder = row["IsFolder"] == true
            || matches!(row["Type"].as_str(), Some("Folder" | "MusicAlbum"));
        let hidden_name = if ancestor {
            row["Name"].as_str().is_some_and(names_hidden)
        } else {
            folder && row["Name"].as_str().is_some_and(explicit)
        };
        self.show_adult || !(labelled(row) || hidden_name)
    }

    fn parent_forbidden(&self, row: &Value, collection_ancestry: bool) -> bool {
        !self.show_adult
            && row["ParentId"]
                .as_str()
                .and_then(|raw| Uuid::parse_str(raw).ok())
                .is_some_and(|parent| {
                    self.forbidden.contains(&parent)
                        && !(collection_ancestry && self.unselected_collections.contains(&parent))
                })
    }

    fn permits_ancestor(&self, row: &Value, item: Uuid, collection_ancestry: bool) -> bool {
        // Choosing which libraries to list does not change a set's eligibility in Movies.
        let unselected_view = collection_ancestry
            && row["Type"] == "CollectionFolder"
            && self.unselected_collections.contains(&item);
        !self.closed
            && (!self.forbidden.contains(&item) || unselected_view)
            && self.membership_not_denied(item)
            && self.eligible_content(row, true)
            && !self.parent_forbidden(row, collection_ancestry)
    }

    /// A direct listing cannot overturn an earlier ancestry rejection.
    pub(super) fn permits_child(&self, row: &Value) -> bool {
        self.eligible(row) && id(row).is_ok_and(|item| self.not_denied(item))
    }

    pub(super) fn not_denied(&self, item: Uuid) -> bool {
        !self.closed && !self.forbidden.contains(&item) && self.membership_not_denied(item)
    }

    fn membership_not_denied(&self, item: Uuid) -> bool {
        self.membership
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

    /// Whether the last ancestry check of this title was refused with a 500,
    /// so a caller that must tell "not checked" from "hidden" can do so.
    pub(super) fn ancestry_unchecked(&self, item: Uuid) -> bool {
        self.unchecked
            .read()
            .is_ok_and(|unchecked| unchecked.contains(&item))
    }

    fn clear_unchecked(&self, item: Uuid) {
        if let Ok(mut unchecked) = self.unchecked.write() {
            unchecked.remove(&item);
        }
    }

    fn mark_unchecked(&self, item: Uuid) {
        if let Ok(mut unchecked) = self.unchecked.write()
            && unchecked.len() < MAX_ENTRIES
        {
            unchecked.insert(item);
        }
    }

    fn remember(&self, item: Uuid, root: Option<Uuid>) {
        self.clear_unchecked(item);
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
        self.prepare_while(server, rows, || true)
    }

    /// Stop scheduling ancestry requests when the caller no longer needs the page.
    pub(super) fn prepare_while<'a>(
        &self,
        server: &Server,
        rows: impl IntoIterator<Item = &'a Value>,
        wanted: impl Fn() -> bool + Sync,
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
                // What is told from kept answers leaves it out, and does not fail for it: the server was
                // asked already, and the news ask it again.
                .filter(|item| !(super::server::is_replay() && self.ancestry_unchecked(*item)))
                .take(MAX_PROBES.min(MAX_ENTRIES.saturating_sub(known.len())))
                .collect::<Vec<_>>()
        };
        Self::probe(&pending, wanted, |item| self.check(server, item))
    }

    /// Preserve the normal batched path until the first full folder check fails.
    pub(super) fn prepare_shelf<'a>(
        &self,
        server: &Server,
        rows: impl IntoIterator<Item = &'a Value>,
    ) -> Result<(), Failure> {
        if self.folders.needs_proof() {
            let rows = rows.into_iter().cloned().collect::<Vec<_>>();
            self.prove_short(server, &rows)
        } else {
            self.prepare_rows(server, rows)
        }
    }

    /// When the server cannot list its folders, a short shelf can still prove each place.
    pub(super) fn prove_short(&self, server: &Server, rows: &[Value]) -> Result<(), Failure> {
        match self.prepare_found(server, rows) {
            Ok(()) | Err(Failure::Unavailable | Failure::RateLimited) => {}
            Err(error) => return Err(error),
        }
        for row in rows.iter().filter(|row| self.permits_found(row)) {
            if let Ok(item) = id(row) {
                self.folders.prove(item);
            }
        }
        Ok(())
    }

    /// While the folder scan is unavailable, try a sibling if the first title
    /// cannot vouch for its directory. Never let that proof admit the refused title.
    pub(super) fn verify_children<'a>(
        &self,
        server: &Server,
        rows: impl Iterator<Item = &'a Value>,
    ) -> Result<HashSet<Uuid>, Failure> {
        if self.restricted() && self.physical.is_empty() {
            return Ok(HashSet::new());
        }
        let mut groups = HashMap::<(bool, Place), Vec<(Uuid, &Value)>>::new();
        let mut seen = HashSet::new();
        for row in rows {
            let item = id(row)?;
            if !seen.insert(item) {
                continue;
            }
            let place = if self.restricted() {
                Place::Title(item)
            } else {
                Place::of(row).ok_or(Failure::InvalidReply)?
            };
            groups
                .entry((self.ancestry_unchecked(item), place))
                .or_default()
                .push((item, row));
        }
        // A page can time out. Give untried titles a turn before spending
        // another deadline on the same refusals, even within one folder.
        let missing = std::sync::Mutex::new(HashSet::new());
        for retry in [false, true] {
            let batch: HashMap<_, _> = groups
                .iter()
                .filter(|((failed, _), _)| *failed == retry)
                .map(|(_, items)| (items[0].0, items))
                .collect();
            let first: Vec<_> = batch.keys().copied().collect();
            Self::probe_parallel(
                &first,
                || self.folders.waiting(),
                |head, stopped| {
                    for &(item, row) in batch[&head] {
                        if stopped.load(Ordering::Acquire) || !self.folders.waiting() {
                            break;
                        }
                        let cached = self
                            .cached_ancestry(item, row, 0)
                            .filter(|_| !self.ancestry_unchecked(item));
                        let open = if let Some(open) = cached {
                            open
                        } else {
                            if turn_is_over() {
                                return Err(Failure::Unavailable);
                            }
                            if server.closed() || !std::ptr::eq(self, server.visibility()?.as_ref())
                            {
                                return Err(Failure::InvalidRequest);
                            }
                            match server
                                .ancestors(item)
                                .and_then(|reply| self.record_ancestry(item, row, 0, &reply, false))
                            {
                                Ok(open) => open,
                                Err(
                                    Failure::AncestryRefused
                                    | Failure::NotListed
                                    | Failure::InvalidReply,
                                ) => {
                                    self.mark_unchecked(item);
                                    missing
                                        .lock()
                                        .map_err(|_| Failure::Unavailable)?
                                        .insert(item);
                                    continue;
                                }
                                Err(error) => return Err(error),
                            }
                        };
                        if open && self.permits_found(row) {
                            self.folders.prove(item);
                        }
                    }
                    Ok(())
                },
            )?;
            if turn_is_over() {
                return Err(Failure::Unavailable);
            }
        }
        missing.into_inner().map_err(|_| Failure::Unavailable)
    }

    /// A search looks into every folder, also into one that browsing hides, and its rows do not say
    /// so. Learn what is above them, once for each folder. Ask [`Self::permits_found`] then.
    pub(super) fn prepare_found(&self, server: &Server, rows: &[Value]) -> Result<(), Failure> {
        self.prepare(server, rows)?;
        if self.restricted() || self.show_adult {
            return Ok(());
        }
        let set = self.folders.set();
        let mut items = Vec::new();
        let mut places = HashMap::new();
        {
            let mut known = self.places.write().map_err(|_| Failure::Unavailable)?;
            if known.set != set {
                *known = Places {
                    set,
                    open: HashMap::new(),
                };
            }
            let mut unique = HashSet::new();
            for row in rows
                .iter()
                .filter(|row| row["Type"] != "BoxSet" && self.permits(row))
            {
                if let (Ok(item), Some(place)) = (id(row), Place::of(row)) {
                    if known.open.contains_key(&place) {
                        // A sibling already proved this place. Whatever an
                        // earlier 500 left unanswered is answered by it.
                        self.clear_unchecked(item);
                    } else if unique.insert(place) {
                        items.push(item);
                        places.insert(item, place);
                    }
                }
            }
        }
        Self::probe(
            &items,
            || true,
            |item| {
                if server.closed() || !std::ptr::eq(self, server.visibility()?.as_ref()) {
                    return Err(Failure::InvalidRequest);
                }
                let open = match server.ancestors(item) {
                    Ok(reply) => {
                        self.clear_unchecked(item);
                        self.open_ancestry(item, &reply)
                    }
                    // Nobody knows where it is, so it is not shown. The next search asks again.
                    Err(Failure::NotListed | Failure::Denied | Failure::InvalidReply) => {
                        self.clear_unchecked(item);
                        return Ok(());
                    }
                    Err(Failure::AncestryRefused) => {
                        self.mark_unchecked(item);
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                };
                if let Ok(mut known) = self.places.write()
                    && known.set == set
                    && known.open.len() < MAX_ENTRIES
                {
                    known.open.insert(places[&item], open);
                }
                Ok(())
            },
        )
    }

    /// Release a row after checking its ancestry. Keep the individual proof
    /// so that later catalogue and artwork filters reach the same decision.
    pub(super) fn release_found(&self, row: &Value) -> Result<bool, Failure> {
        if !self.permits_child(row) || self.restricted() && self.physical.is_empty() {
            return Ok(false);
        }
        let item = id(row)?;
        let set = self.folders.set();
        let waiting = self.folders.waiting();
        let checked = self.cached_ancestry(item, row, set);
        if waiting && checked.is_none() {
            return Err(Failure::FoldersLoading);
        }
        if self.ancestry_unchecked(item) {
            return Err(if waiting {
                Failure::FoldersLoading
            } else {
                Failure::AncestryRefused
            });
        }
        if !self.permits_found(row) || waiting && checked != Some(true) {
            return Ok(false);
        }
        self.folders.place(row);
        if waiting {
            self.folders.prove(item);
        }
        if self.folders.hides_row(row) || self.folders.hides(&item.simple().to_string()) {
            if self.folders.waiting() {
                return Err(Failure::FoldersLoading);
            }
            return Ok(false);
        }
        Ok(true)
    }

    /// An on-demand list can check individual rows while the shared scan is
    /// incomplete. If the list has already failed, keep individually verified
    /// titles even when some ancestry checks still have no verdict.
    pub(super) fn release_shelf<'a>(
        &self,
        server: &Server,
        rows: &'a [Value],
    ) -> Result<Vec<&'a Value>, Failure> {
        if self.folders.waiting() {
            let fallback = self.folders.needs_proof();
            match self.prepare_found(server, rows) {
                Ok(()) => {}
                Err(Failure::Unavailable | Failure::RateLimited) if fallback => {}
                Err(error) => return Err(error),
            }
            let mut open = Vec::new();
            let mut incomplete = false;
            for row in rows {
                match self.release_found(row) {
                    Ok(true) => open.push(row),
                    Ok(false) => {}
                    Err(Failure::FoldersLoading) if fallback => incomplete = true,
                    Err(error) => return Err(error),
                }
            }
            if incomplete && open.is_empty() {
                return Err(Failure::FoldersLoading);
            }
            return Ok(open);
        }
        self.prepare(server, rows)?;
        Ok(rows
            .iter()
            .filter(|row| self.permits(row) && !self.folders.hides_row(row))
            .collect())
    }

    /// Whether a row of a search may be shown: it is itself allowed, and so is every folder above it.
    pub(super) fn permits_found(&self, row: &Value) -> bool {
        self.permits(row)
            && (self.restricted()
                || self.show_adult
                || Place::of(row).is_some_and(|place| {
                    let known = self.places.read();
                    known.is_ok_and(|known| known.open.get(&place) == Some(&true))
                }))
    }

    /// Whether every folder up to the library is one that browsing shows.
    fn open_ancestry(&self, item: Uuid, reply: &Value) -> bool {
        self.permits_ancestry(item, reply, false)
            && reply
                .as_array()
                .is_some_and(|chain| chain.iter().any(|row| row["Type"] == "CollectionFolder"))
    }

    /// Collections can live outside a physical library. Their own ancestors
    /// must still be visible before a member can supply their artwork.
    pub(super) fn permits_collection_ancestry(&self, item: Uuid, reply: &Value) -> bool {
        self.permits_ancestry(item, reply, true)
    }

    fn permits_ancestry(&self, item: Uuid, reply: &Value, collection_ancestry: bool) -> bool {
        let Some(chain) = reply.as_array().filter(|rows| rows.len() <= MAX_DEPTH) else {
            return false;
        };
        let mut seen = HashSet::from([item]);
        chain.iter().all(|row| {
            id(row).is_ok_and(|above| {
                seen.insert(above) && self.permits_ancestor(row, above, collection_ancestry)
            })
        })
    }

    /// An ids query may include closed titles. Return only definite withdrawals.
    /// A failed optional check leaves the batched answer intact. Playback still
    /// requires its own PlaybackInfo request. So a long list on a slow server is
    /// shown after a while, and the next request goes on with the other titles.
    pub(super) fn confirm_titles(
        &self,
        server: &Server,
        ids: impl Iterator<Item = Uuid>,
    ) -> Result<HashSet<Uuid>, Failure> {
        let mut pending = ids.collect::<Vec<_>>();
        let mut missing = HashSet::new();
        if pending.is_empty() {
            return Ok(missing);
        }
        let account = match server.account_details() {
            Ok(account) => account,
            Err(error @ (Failure::AccountClosed | Failure::Expired)) => return Err(error),
            Err(_) => return Ok(missing),
        };
        let policy = &account["Policy"];
        {
            let mut cache = self.confirmed.write().unwrap_or_else(|e| e.into_inner());
            if cache.policy != *policy {
                cache.policy = policy.clone();
                cache.titles.clear();
            }
            if policy["EnableAllFolders"] == true {
                return Ok(missing);
            }
            pending.retain(|item| match cache.titles.get(item) {
                Some(TitleAccess::Listed) => false,
                Some(TitleAccess::Missing(at)) if at.elapsed() < Duration::from_secs(180) => {
                    missing.insert(*item);
                    false
                }
                _ => true,
            });
        }

        let missing = std::sync::Mutex::new(missing);
        let limit = server.patience.min(CONFIRMATION);
        let check = |item| {
            let answer = match server.probe_item(item) {
                Ok(row) if id(&row).ok() == Some(item) => TitleAccess::Listed,
                Err(Failure::NotListed) => {
                    missing
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(item);
                    TitleAccess::Missing(Instant::now())
                }
                Err(
                    error @ (Failure::Expired
                    | Failure::AccountClosed
                    | Failure::RateLimited
                    | Failure::Unavailable),
                ) => return Err(error),
                _ => return Ok(()),
            };
            // Preserve completed checks even when another worker stops the batch.
            let mut cache = self.confirmed.write().unwrap_or_else(|e| e.into_inner());
            if cache.policy == *policy
                && (cache.titles.len() < MAX_ENTRIES || cache.titles.contains_key(&item))
            {
                cache.titles.insert(item, answer);
            }
            Ok(())
        };
        let probe = || Self::probe(&pending, || true, check);
        let outcome = match turn_left() {
            Some(_) => probe(),
            None => in_turn(limit, probe),
        };
        match outcome {
            Err(error @ (Failure::AccountClosed | Failure::Expired)) => Err(error),
            _ => Ok(missing.into_inner().unwrap_or_else(|e| e.into_inner())),
        }
    }

    fn probe(
        pending: &[Uuid],
        wanted: impl Fn() -> bool + Sync,
        check: impl Fn(Uuid) -> Result<(), Failure> + Sync,
    ) -> Result<(), Failure> {
        if pending.len() <= WORKERS {
            for &item in pending {
                if !wanted() {
                    break;
                }
                check(item)?;
            }
            return Ok(());
        }
        Self::probe_parallel(pending, wanted, |id, _| check(id))
    }

    /// Set listings can each require multiple pages, so share even a small group across workers.
    pub(super) fn probe_parallel(
        pending: &[Uuid],
        wanted: impl Fn() -> bool + Sync,
        check: impl Fn(Uuid, &AtomicBool) -> Result<(), Failure> + Sync,
    ) -> Result<(), Failure> {
        let failed = AtomicBool::new(false);
        match pending {
            [] => return Ok(()),
            [only] => return check(*only, &failed),
            _ => {}
        }
        let wanted = &wanted;
        let check = &check;
        let left = turn_left();
        let asks = super::server::wanted();
        let late = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for chunk in pending.chunks(pending.len().div_ceil(WORKERS)) {
                let (failed, late) = (&failed, &late);
                let asks = asks.clone();
                workers.push(
                    std::thread::Builder::new()
                        .spawn_scoped(scope, move || -> Result<(), Failure> {
                            let work = || {
                                for &item in chunk {
                                    if failed.load(Ordering::Acquire) || !wanted() {
                                        break;
                                    }
                                    if let Err(error) = check(item, failed) {
                                        failed.store(true, Ordering::Release);
                                        return Err(error);
                                    }
                                }
                                Ok(())
                            };
                            let work = || match left {
                                Some(left) => in_turn(left, || {
                                    let result = work();
                                    late.fetch_or(turn_is_over(), Ordering::AcqRel);
                                    result
                                }),
                                None => work(),
                            };
                            match asks {
                                Some(asks) => super::server::while_wanted(asks, work),
                                None => work(),
                            }
                        })
                        .map_err(|_| Failure::Unavailable)?,
                );
            }
            // A concurrent transport failure must not mask an expired login.
            let mut outcome = Ok(());
            for worker in workers {
                let result = worker.join().unwrap_or(Err(Failure::Unavailable));
                if outcome.is_ok()
                    || matches!(result, Err(Failure::Expired))
                    || matches!(result, Err(Failure::AccountClosed))
                        && !matches!(outcome, Err(Failure::Expired))
                {
                    outcome = result;
                }
            }
            if late.load(Ordering::Acquire) {
                end_turn();
            }
            outcome
        })
    }

    pub(super) fn forget_root(&self, root: Uuid) {
        if let Ok(mut cache) = self.confirmed.write() {
            cache.titles.clear();
        }
        if let Ok(mut known) = self.membership.write() {
            known.retain(|_, parent| *parent != Some(root));
        }
        if let Ok(mut known) = self.places.write() {
            known.open.clear();
        }
    }

    pub(super) fn retry_absent(&self) {
        if super::server::is_replay() {
            return;
        }
        if let Ok(mut absent) = self.absent.write()
            && let Ok(mut known) = self.membership.write()
        {
            for id in absent.drain() {
                known.remove(&id);
            }
        }
    }

    fn check(&self, server: &Server, item: Uuid) -> Result<(), Failure> {
        if server.closed() || !std::ptr::eq(self, server.visibility()?.as_ref()) {
            return Err(Failure::InvalidRequest);
        }
        match server.ancestors(item) {
            Ok(reply) => self.remember(item, self.public_ancestry(item, &reply)),
            Err(Failure::NotListed) => {
                self.remember(item, None);
                if let Ok(mut absent) = self.absent.write()
                    && absent.len() < MAX_ENTRIES
                {
                    absent.insert(item);
                }
            }
            Err(Failure::Denied) => self.remember(item, None),
            // Not shown now, but never cached as hidden: the next request asks again.
            Err(Failure::AncestryRefused | Failure::InvalidReply) => self.mark_unchecked(item),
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
            if !seen.insert(parent) || !self.permits_ancestor(row, parent, false) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_ancestry_overwrite_clears_unchecked_mark() {
        let root = Uuid::from_u128(1);
        let item = Uuid::from_u128(2);
        let visibility = Visibility {
            choices: Some(Vec::new()),
            physical: HashSet::from([root]),
            ..Default::default()
        };
        assert!(visibility.restricted());

        visibility.mark_unchecked(item);
        assert!(visibility.ancestry_unchecked(item));

        let row = json!({
            "Id": item.simple().to_string(),
            "Type": "Movie",
            "ParentId": root.simple().to_string(),
        });
        let reply = json!([{
            "Id": root.simple().to_string(),
            "Type": "CollectionFolder",
            "Name": "Movies",
            "CollectionType": "movies",
        }]);

        let allowed = visibility
            .record_ancestry(item, &row, 0, &reply, true)
            .expect("valid ancestry reply");
        assert!(allowed);
        assert!(!visibility.ancestry_unchecked(item));
    }
}
