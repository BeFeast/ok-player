//! What a paired phone browses. The phone has its own shelves and folder
//! grants over the window's session, so a list opened on the phone never
//! evicts rows the window still shows. The visibility policy is the session's
//! own: nothing here reads or changes it.
use super::libraries::{self, Libraries};
use super::visibility::Visibility;
use super::{
    Catalogue, Failure, Jellyfin, Scope, Server, Session, Shelf, catalogue, discover, movies,
    posters,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::Arc;
use uuid::Uuid;

/// Rows a phone can still play or show a picture for, newest list first.
const OFFERED: usize = 2048;
/// Rows handed over to the window's own catalogue for playback.
const ADOPTED: usize = 16;

#[derive(Default)]
pub(super) struct Remote {
    catalogue: Catalogue,
    libraries: Libraries,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RemoteFailure {
    /// The player has no usable Jellyfin session.
    SignedOut,
    /// The id was not issued in this session, or its list was withdrawn.
    Unknown,
    Unavailable(&'static str),
}

pub(crate) struct RemotePage {
    pub(crate) rows: Vec<Value>,
    pub(crate) next: Option<u32>,
}

impl Jellyfin {
    pub(crate) fn remote_continue(&mut self) -> Result<RemotePage, RemoteFailure> {
        self.remote(|me, server, policy| {
            if me.viewing.private {
                return Ok(RemotePage {
                    rows: Vec::new(),
                    next: None,
                });
            }
            // A row over the main films and the shows. Films of other libraries
            // are found where the user looks for them, not on the first screen.
            let mut within: Vec<_> = library_ids(policy, "movies").into_iter().take(1).collect();
            within.extend(library_ids(policy, "tvshows"));
            let mut rows = Vec::new();
            for root in &within {
                let (page, _) =
                    catalogue(server, policy, Some(*root), true, None, true, &me.viewing)?;
                rows.extend(page["items"].as_array().cloned().unwrap_or_default());
            }
            let hides = me.viewing.home_dismissals().unwrap_or_default();
            rows.retain(|row| !discover::dismissed(&hides, row));
            if within.len() > 1 {
                rows.sort_by_key(|row| Reverse(row["lastPlayed"].as_u64()));
            }
            me.offer(json!({"items":rows}), None)
        })
    }

    /// The visible film libraries, the main one first.
    pub(crate) fn remote_movie_libraries(&mut self) -> Result<Vec<Value>, RemoteFailure> {
        self.remote(|_, _, policy| Ok(library_roots(policy, "movies")))
    }

    /// Films of one library, or of the main one.
    pub(crate) fn remote_movies(
        &mut self,
        library: Option<Uuid>,
        offset: u32,
    ) -> Result<RemotePage, RemoteFailure> {
        self.remote(|me, server, policy| {
            let known = library_ids(policy, "movies");
            let within = match library {
                Some(root) if !known.contains(&root) => return Err(Failure::InvalidRequest),
                Some(root) => Some(root),
                // Without a film library, films anywhere are better than none.
                None => known.first().copied(),
            };
            let (page, _) = movies(server, policy, within, offset, true, me.viewing.private)?;
            let next = page["page"]["next"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok());
            me.offer(page, next)
        })
    }

    /// Shows with that name, each with the library it is in.
    pub(crate) fn remote_search_shows(
        &mut self,
        query: &str,
    ) -> Result<Vec<(Uuid, Value)>, RemoteFailure> {
        self.remote(|me, server, policy| {
            me.remote.libraries.issue(policy);
            let mut found = Vec::new();
            for root in library_ids(policy, "tvshows") {
                let shows = me
                    .remote
                    .libraries
                    .find_series(server, policy, root, query.trim())?;
                found.extend(shows.into_iter().map(|show| (root, show)));
            }
            me.remember(found.iter().map(|(_, show)| show.clone()).collect())?;
            Ok(found)
        })
    }

    /// Films and episodes with that name.
    pub(crate) fn remote_search(&mut self, query: &str) -> Result<RemotePage, RemoteFailure> {
        self.remote(|me, server, policy| {
            let (page, _) = catalogue(
                server,
                policy,
                None,
                false,
                Some(query.trim()),
                true,
                &me.viewing,
            )?;
            me.offer(page, None)
        })
    }

    /// The visible library roots of one collection type, in server order.
    pub(crate) fn remote_roots(&mut self, collection: &str) -> Result<Vec<Value>, RemoteFailure> {
        self.remote(|me, _, policy| {
            me.remote.libraries.issue(policy);
            Ok(library_roots(policy, collection))
        })
    }

    /// One page under a folder this phone session was given. A video entry
    /// carries its playable row in `video`, as in the window's library.
    pub(crate) fn remote_children(
        &mut self,
        root: Uuid,
        parent: Uuid,
        offset: u32,
    ) -> Result<RemotePage, RemoteFailure> {
        self.remote(|me, server, policy| {
            me.remote.libraries.issue(policy);
            let page = me
                .remote
                .libraries
                .continue_at(root, parent, offset)
                .ok_or(Failure::InvalidRequest)?;
            let reply = me.remote.libraries.children(
                server,
                policy,
                &me.viewing,
                &mut me.remote.catalogue,
                page,
            )?;
            if reply["accessDenied"] == true {
                me.remote = Remote::default();
                return Err(Failure::Denied);
            }
            // The offered rows below replace the per-folder shelves.
            me.remote.catalogue.forget_children();
            let entries = reply["entries"].as_array().cloned().unwrap_or_default();
            let rows = entries
                .iter()
                .filter_map(|entry| match (&entry["video"], entry["folder"] == true) {
                    (Value::Object(_), _) => Some(entry["video"].clone()),
                    (_, true) => Some(entry.clone()),
                    _ => None,
                })
                .collect();
            me.remember(rows)?;
            Ok(RemotePage {
                rows: entries,
                next: reply["nextOffset"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok()),
            })
        })
    }

    /// JPEG bytes for a row the phone or the window lists.
    pub(crate) fn remote_artwork(&mut self, id: Uuid) -> Result<Vec<u8>, RemoteFailure> {
        self.remote(|me, server, _| {
            let id = me
                .listed_id(id, |catalogue, id| catalogue.allows_artwork(id))
                .ok_or(Failure::InvalidRequest)?;
            let shelves = if me.remote.catalogue.allows_artwork(&id) {
                &me.remote.catalogue
            } else {
                &me.catalogue
            };
            let image = posters::get(server, &id, shelves, me.viewing.posters.as_ref())?;
            STANDARD.decode(image).map_err(|_| Failure::InvalidReply)
        })
    }

    /// Make a row the phone chose known to the window's own catalogue, which
    /// is what authorizes `play`. Returns the row.
    pub(crate) fn remote_adopt(&mut self, id: Uuid) -> Result<Value, RemoteFailure> {
        self.remote(|me, _, _| {
            let id = me
                .listed_id(id, |catalogue, id| catalogue.row(id).is_ok())
                .ok_or(Failure::InvalidRequest)?;
            let row = me
                .remote
                .catalogue
                .row(&id)
                .or_else(|_| me.catalogue.row(&id))?
                .clone();
            let mut rows = vec![row.clone()];
            rows.extend(
                me.catalogue
                    .offered()
                    .iter()
                    .filter(|old| old["id"] != row["id"])
                    .take(ADOPTED - 1)
                    .cloned(),
            );
            me.catalogue
                .update(Shelf::Offered, json!({"items":rows}), &me.viewing)?;
            Ok(row)
        })
    }

    /// Servers write ids with or without hyphens. Rows keep the spelling they
    /// came with, and the phone always sends the short one.
    fn listed_id(&self, id: Uuid, known: impl Fn(&Catalogue, &str) -> bool) -> Option<String> {
        [id.simple().to_string(), id.hyphenated().to_string()]
            .into_iter()
            .find(|id| known(&self.remote.catalogue, id) || known(&self.catalogue, id))
    }

    fn offer(&mut self, mut page: Value, next: Option<u32>) -> Result<RemotePage, Failure> {
        self.viewing.redact(&mut page);
        let rows = page["items"].as_array().cloned().unwrap_or_default();
        self.remember(rows.clone())?;
        Ok(RemotePage { rows, next })
    }

    fn remember(&mut self, fresh: Vec<Value>) -> Result<(), Failure> {
        let ids: HashSet<String> = fresh
            .iter()
            .filter_map(|row| row["id"].as_str().map(str::to_owned))
            .collect();
        let mut rows = fresh;
        rows.extend(
            self.remote
                .catalogue
                .offered()
                .iter()
                .filter(|row| row["id"].as_str().is_some_and(|id| !ids.contains(id)))
                .cloned(),
        );
        rows.truncate(OFFERED);
        self.remote
            .catalogue
            .update(Shelf::Offered, json!({"items":rows}), &self.viewing)
            .map(drop)
    }

    fn remote<T>(
        &mut self,
        work: impl FnOnce(&mut Self, &Arc<Server>, &Visibility) -> Result<T, Failure>,
    ) -> Result<T, RemoteFailure> {
        let Session::Ready(server) = &self.session else {
            return Err(RemoteFailure::SignedOut);
        };
        // Before the player's own policy check nothing may be listed.
        if !matches!(self.scope, Scope::Configured) {
            return Err(RemoteFailure::SignedOut);
        }
        let server = Arc::clone(server);
        let policy = server.visibility().map_err(RemoteFailure::from)?;
        let result = work(self, &server, &policy);
        if matches!(&result, Err(error) if error.expired()) {
            // As in `request`: the window learns of it from its next request.
            self.clear_playback();
            self.session = Session::SignedOut;
        }
        result.map_err(RemoteFailure::from)
    }
}

/// The visible libraries of one collection type, in server order, but one that
/// carries the plain name of its kind comes first: that is the main one.
fn library_roots(policy: &Visibility, collection: &str) -> Vec<Value> {
    let mut roots: Vec<_> = libraries::root_entries(policy)
        .into_iter()
        .filter(|root| {
            root["collection"]
                .as_str()
                .is_some_and(|kind| kind.eq_ignore_ascii_case(collection))
        })
        .collect();
    if collection == "movies" {
        roots.sort_by_key(|root| {
            !root["title"]
                .as_str()
                .is_some_and(|title| title.trim().eq_ignore_ascii_case("movies"))
        });
    }
    roots
}

fn library_ids(policy: &Visibility, collection: &str) -> Vec<Uuid> {
    library_roots(policy, collection)
        .iter()
        .filter_map(|root| Uuid::try_parse(root["id"].as_str()?).ok())
        .collect()
}

impl From<Failure> for RemoteFailure {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Expired => Self::SignedOut,
            Failure::InvalidRequest => Self::Unknown,
            other => Self::Unavailable(other.message()),
        }
    }
}

impl Libraries {
    /// Grant the visible roots once per policy.
    fn issue(&mut self, policy: &Visibility) {
        if self.is_empty() {
            self.load(policy);
        }
    }
}
