//! What a paired phone browses. The phone has its own shelves and its own place
//! in every folder over the window's session, so a list opened on the phone never
//! evicts rows the window still shows. The folders themselves are shared: what the
//! server refuses to one is closed for the other. The visibility policy is the
//! session's own: nothing here reads or changes it.
use super::discover::Source;
use super::libraries::{self, Libraries};
use super::visibility::Visibility;
use super::{
    Catalogue, Failure, Jellyfin, Scope, Server, Session, Shelf, allowed, catalogue, discover,
    movies,
    picture::{Download, Picture},
    turn_is_over,
};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::{Arc, Weak};
use uuid::Uuid;

/// Rows a phone can still play or show a picture for, newest list first.
const OFFERED: usize = 2048;
/// Rows handed over to the window's own catalogue for playback.
const ADOPTED: usize = 16;

#[derive(Default)]
pub(super) struct Remote {
    pub(super) catalogue: Catalogue,
    /// What the refusals that phones have met closed, until the window hears of it. It still shows
    /// the rows, and they are void also when a phone has opened the folder again.
    pub(super) untold: HashSet<(Uuid, Uuid)>,
    /// Something was refused since the content policy came. A title that the phone has no copy of
    /// may have gone with it, also when the window still lists it on a shelf.
    pub(super) refused: bool,
    /// It is this device that lists, not a phone somewhere else: the places kept here are its own.
    pub(super) own: bool,
    /// Lives as long as nothing is hidden or refused that an answer may have named. A new content
    /// policy puts another [`Remote`] in this place.
    answers: Arc<()>,
    missing_folders: bool,
}

impl Remote {
    /// What was answered before may name something that is closed now.
    pub(super) fn withdraw_answers(&mut self) {
        self.answers = Arc::default();
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RemoteFailure {
    /// The player has no usable Jellyfin session.
    SignedOut,
    /// The id was not issued in this session, or its list was withdrawn.
    Unknown,
    /// The server does not let the account open what was asked for.
    Refused(&'static str),
    Unavailable(&'static str),
}

/// Shows with the library each is in, and why libraries are missing when some gave no answer.
pub(crate) struct RemoteShows {
    pub(crate) found: Vec<(Uuid, Value)>,
    pub(crate) missing: Option<&'static str>,
    answers: Weak<()>,
    server: Weak<Server>,
}

impl RemoteShows {
    /// Whether nothing was hidden or refused since they were found. Never waits.
    pub(crate) fn may_be_shown(&self) -> bool {
        let server = self.server.upgrade();
        self.answers.strong_count() > 0 && server.is_some_and(|server| !server.stopped())
    }
}

#[derive(Default)]
pub(crate) struct RemoteLibraries {
    pub(crate) films: Vec<Value>,
    pub(crate) others: Vec<Value>,
}

/// What a phone or a window is told of the sets that could not be checked.
pub(crate) fn collections_missing(count: usize) -> String {
    if count == 1 {
        "Could not check 1 collection. Try again.".to_owned()
    } else {
        format!("Could not check {count} collections. Try again.")
    }
}

pub(crate) struct RemotePage {
    pub(crate) rows: Vec<Value>,
    pub(crate) next: Option<u32>,
    pub(crate) missing: Option<String>,
    /// How many sets were left out of this page, so a phone answer that read
    /// on to another page can add them up instead of dropping the first.
    pub(crate) missing_count: usize,
}

impl Jellyfin {
    /// To be said before each question, because a new content policy forgets it.
    pub(crate) fn lists_own_places(&mut self, own: bool) {
        self.remote.own = own;
    }

    pub(crate) fn remote_continue(&mut self) -> Result<RemotePage, RemoteFailure> {
        self.remote(|me, server, policy| {
            policy.folders().require_list_or_fallback()?;
            if me.viewing.private {
                return Ok(RemotePage {
                    rows: Vec::new(),
                    next: None,
                    missing: None,
                    missing_count: 0,
                });
            }
            // A row over the main films and the shows. Films of other libraries
            // are found where the user looks for them, not on the first screen.
            let mut within: Vec<_> = library_ids(policy, "movies").into_iter().take(1).collect();
            within.extend(library_ids(policy, "tvshows"));
            let mut rows = Vec::new();
            let mut missing = None;
            for &root in &within {
                let open = me.libraries.try_shut(server, root);
                let page = open.and_then(|()| {
                    catalogue(server, policy, Some(root), true, None, true, &me.viewing)
                });
                let page = match me.of_library(server, root, page)? {
                    Ok((page, _)) => page,
                    Err(why) => {
                        missing = Some(why);
                        continue;
                    }
                };
                let items = page["items"].as_array().cloned().unwrap_or_default();
                rows.extend(items.into_iter().map(|row| (row, Some((root, root)))));
            }
            let hides = me.viewing.home_dismissals().unwrap_or_default();
            rows.retain(|(row, _)| !discover::dismissed(&hides, row));
            if me.remote.own {
                me.viewing.show_places(rows.iter_mut().map(|(row, _)| row));
                // One that was seen to its end here has no place to go on from, and the server does
                // not know that.
                rows.retain(|(row, _)| row["played"] != true || row["position"] != 0.0);
                let id = |row: &Value| Uuid::try_parse(row["id"].as_str()?).ok();
                let listed = rows.iter().filter_map(|(row, _)| id(row)).collect();
                let begun = me.viewing.begun_here(server, policy, &listed)?;
                rows.extend(begun.into_iter().map(|row| {
                    let root = id(&row).and_then(|item| policy.proven_root(item));
                    (row, root.map(|root| (root, root)))
                }));
            }
            if let Some(why) = missing.filter(|_| rows.is_empty()) {
                return Err(why);
            }
            if within.len() > 1 || me.remote.own {
                rows.sort_by_key(|(row, _)| Reverse(row["lastPlayed"].as_u64()));
            }
            me.offer(rows, None)
        })
    }

    /// The visible film libraries, the main one first, and those that are neither for films nor for
    /// shows and can still hold videos.
    pub(crate) fn remote_libraries(&mut self) -> Result<RemoteLibraries, RemoteFailure> {
        self.remote(|_, _, policy| {
            let mut others = libraries::root_entries(policy);
            others.retain(|root| {
                let kind = root["collection"].as_str();
                let has_own_folder = kind.is_some_and(|kind| {
                    ["movies", "tvshows"]
                        .iter()
                        .any(|own| kind.eq_ignore_ascii_case(own))
                });
                let id = root["id"].as_str().and_then(|id| Uuid::try_parse(id).ok());
                !has_own_folder
                    && libraries::holds_videos(kind)
                    && id.is_some_and(|id| policy.can_list(id))
            });
            Ok(RemoteLibraries {
                films: library_roots(policy, "movies"),
                others,
            })
        })
    }

    /// Films of one library, or of the main one.
    pub(crate) fn remote_movies(
        &mut self,
        library: Option<Uuid>,
        offset: u32,
    ) -> Result<RemotePage, RemoteFailure> {
        self.remote(|me, server, policy| {
            policy.folders().require_list_or_fallback()?;
            let known = library_ids(policy, "movies");
            let within = match library {
                Some(root) if !known.contains(&root) => return Err(Failure::InvalidRequest),
                Some(root) => Some(root),
                // Without a film library, films anywhere are better than none.
                None => known.first().copied(),
            };
            let folders = policy.folders();
            if me.remote.missing_folders && folders.needs_proof() {
                folders.retry_in_turn(server)?;
            }
            me.remote.missing_folders = folders.needs_proof();
            if me.remote.missing_folders {
                return Err(Failure::FoldersUnavailable);
            }
            let page = movies(server, policy, within, offset, true, me.viewing.private);
            let (page, _) = match within {
                Some(root) => {
                    if matches!(page, Err(Failure::Denied)) {
                        me.libraries.refuse(root, policy);
                    }
                    page?
                }
                None => page?,
            };
            let next = page["page"]["next"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok());
            let rows = page["items"].as_array().cloned().unwrap_or_default();
            let folder = within.map(|root| (root, root));
            me.offer(rows.into_iter().map(|row| (row, folder)).collect(), next)
        })
    }

    /// Shows with that name. A library that the server refuses, or has no more, does not hide those of
    /// the others.
    pub(crate) fn remote_search_shows(
        &mut self,
        query: &str,
    ) -> Result<RemoteShows, RemoteFailure> {
        let (found, missing) = self.remote(|me, server, policy| {
            policy.folders().require_list_or_fallback()?;
            let mut found = Vec::new();
            let mut missing = None;
            for root in library_ids(policy, "tvshows") {
                let shows = me.libraries.find_series(server, policy, root, query.trim());
                match me.of_library(server, root, shows)? {
                    Ok(shows) => found.extend(shows.into_iter().map(|show| (root, show))),
                    Err(why) => missing = Some(why.message()),
                }
            }
            let shows = found.iter();
            me.remember(
                shows
                    .map(|(root, show)| (show.clone(), Some((*root, *root))))
                    .collect(),
            )?;
            Ok((found, missing))
        })?;
        // Only now: a refusal of this question has had its say in `missing`.
        let answers = Arc::downgrade(&self.remote.answers);
        let Session::Ready(server) = &self.session else {
            return Err(RemoteFailure::SignedOut);
        };
        Ok(RemoteShows {
            found,
            missing,
            answers,
            server: Arc::downgrade(server),
        })
    }

    /// Films and episodes with that name.
    pub(crate) fn remote_search(&mut self, query: &str) -> Result<RemotePage, RemoteFailure> {
        self.remote(|me, server, policy| {
            policy.folders().require_list_or_fallback()?;
            let (page, _) = catalogue(
                server,
                policy,
                None,
                false,
                Some(query.trim()),
                true,
                &me.viewing,
            )?;
            let rows = page["items"].as_array().cloned().unwrap_or_default();
            // The policy may know the library. Otherwise nobody does.
            let library = |row: &Value| {
                let item = Uuid::try_parse(row["id"].as_str()?).ok()?;
                policy.proven_root(item).map(|root| (root, root))
            };
            let rows = rows.into_iter().map(|row| {
                let library = library(&row);
                (row, library)
            });
            me.offer(rows.collect(), None)
        })
    }

    /// The visible library roots of one collection type, in server order.
    pub(crate) fn remote_roots(&mut self, collection: &str) -> Result<Vec<Value>, RemoteFailure> {
        self.remote(|_, _, policy| Ok(library_roots(policy, collection)))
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
            // Also an id from before something was hidden.
            if !policy.can_list(root) {
                return Err(Failure::InvalidRequest);
            }
            let page = me
                .libraries
                .continue_at(root, parent, offset)
                .ok_or(Failure::InvalidRequest)?;
            let reply = me.libraries.children(
                server,
                policy,
                &me.viewing,
                &mut me.remote.catalogue,
                page,
            )?;
            if reply["accessDenied"] == true {
                return Err(Failure::Denied);
            }
            // The offered rows below replace the per-folder shelves.
            me.remote.catalogue.forget_children();
            let mut entries = reply["entries"].as_array().cloned().unwrap_or_default();
            if me.remote.own {
                let videos = entries
                    .iter_mut()
                    .filter_map(|entry| entry.get_mut("video"));
                me.viewing.show_places(videos);
            }
            let rows = entries
                .iter()
                .filter_map(|entry| match (&entry["video"], entry["folder"] == true) {
                    (Value::Object(_), _) => Some(entry["video"].clone()),
                    (_, true) => Some(entry.clone()),
                    _ => None,
                })
                .map(|row| (row, Some((root, parent))))
                .collect();
            me.remember(rows)?;
            let missing = reply["missing"].as_str().map(str::to_owned);
            if missing.is_some() && entries.is_empty() && reply["nextOffset"].is_null() {
                return Err(Failure::CollectionsUnavailable);
            }
            Ok(RemotePage {
                rows: entries,
                missing,
                missing_count: reply["missingCount"].as_u64().unwrap_or(0) as usize,
                next: reply["nextOffset"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok()),
            })
        })
    }

    /// JPEG bytes for a row the phone or the window lists.
    #[cfg(test)]
    pub(crate) fn remote_artwork(&mut self, id: Uuid) -> Result<Vec<u8>, RemoteFailure> {
        let plan = self.plan_picture(id, false)?;
        let data = plan.fetch()?;
        self.finish_picture(id, &plan, data)
    }

    pub(crate) fn plan_picture(&mut self, id: Uuid, wide: bool) -> Result<Picture, RemoteFailure> {
        self.remote(|me, server, policy| {
            me.prove_browsed(server, policy, id)?;
            let item = id;
            let id = me
                .listed_id(id, |catalogue, id| catalogue.allows_artwork(id))
                .ok_or(Failure::InvalidRequest)?;
            me.still_listed(server, policy, item, &id)?;
            let shelves = if me.remote.catalogue.allows_artwork(&id) {
                &me.remote.catalogue
            } else {
                &me.catalogue
            };
            if wide {
                shelves.title(&id)?;
            }
            Picture::new(me, server, shelves, id, wide)
        })
    }

    pub(crate) fn finish_picture(
        &mut self,
        id: Uuid,
        plan: &Picture,
        data: Download,
    ) -> Result<Vec<u8>, RemoteFailure> {
        self.remote(|me, server, policy| {
            let key = me
                .listed_id(id, |catalogue, key| catalogue.allows_artwork(key))
                .ok_or(Failure::InvalidRequest)?;
            let shelf = if me.remote.catalogue.allows_artwork(&key) {
                &me.remote.catalogue
            } else {
                &me.catalogue
            };
            if !plan.matches(server, shelf) {
                return Err(Failure::InvalidRequest);
            }
            me.still_listed(server, policy, id, &key)?;
            Ok(data.finish())
        })
    }

    /// Make a row the phone chose known to the window's own catalogue, which
    /// is what authorizes `play`. Returns the row.
    pub(crate) fn remote_adopt(&mut self, id: Uuid) -> Result<Value, RemoteFailure> {
        self.remote(|me, server, policy| {
            me.prove_browsed(server, policy, id)?;
            let item = id;
            let id = me
                .listed_id(id, |catalogue, id| catalogue.row_to_ask(id).is_ok())
                .ok_or(Failure::InvalidRequest)?;
            me.still_listed(server, policy, item, &id)?;
            let row = me
                .remote
                .catalogue
                .row(&id)
                .or_else(|_| me.catalogue.row_to_ask(&id))?
                .clone();
            // The choice opens it for the window as long as what listed it for the phone.
            let source = me.remote.catalogue.copy(&id).cloned();
            let source = source.unwrap_or_else(|| me.catalogue.source(&id));
            let chosen = vec![(row.clone(), source)];
            me.catalogue
                .keep_copies(Shelf::Offered, chosen, ADOPTED, &me.viewing)?;
            Ok(row)
        })
    }

    /// Only a row actually offered to this phone can request an individual check.
    /// A poster and a tap share that check until the complete folder list replaces it.
    fn prove_browsed(
        &self,
        server: &Server,
        policy: &Visibility,
        item: Uuid,
    ) -> Result<(), Failure> {
        let folders = policy.folders();
        if folders.waiting()
            && let Some(id) = [item.simple().to_string(), item.hyphenated().to_string()]
                .into_iter()
                .find(|id| self.remote.catalogue.copy(id).is_some())
            && folders.hides(&id)
            && let Some(mut row) = folders.location(&id)
        {
            let listed = self
                .remote
                .catalogue
                .artwork_row(&id)
                .ok_or(Failure::InvalidRequest)?;
            row["Type"] = listed["kind"].clone();
            // A virtual collection has no physical root. Its checked members,
            // never an ancestry probe on the collection, authorize its cover.
            if row["Type"] == "BoxSet" {
                return Ok(());
            }
            policy.prepare_found(server, std::slice::from_ref(&row))?;
            if !policy.release_found(&row)? {
                return Err(Failure::Hidden);
            }
        }
        Ok(())
    }

    /// Servers write ids with or without hyphens. Rows keep the spelling they
    /// came with, and the phone always sends the short one.
    fn listed_id(&self, id: Uuid, known: impl Fn(&Catalogue, &str) -> bool) -> Option<String> {
        [id.simple().to_string(), id.hyphenated().to_string()]
            .into_iter()
            .find(|id| known(&self.remote.catalogue, id) || known(&self.catalogue, id))
    }

    /// Rows with the folder that listed each, when it is known.
    fn offer(
        &mut self,
        listed: Vec<(Value, Option<(Uuid, Uuid)>)>,
        next: Option<u32>,
    ) -> Result<RemotePage, Failure> {
        let open = listed.into_iter();
        let open = open.filter(|(row, _)| !self.remote.catalogue.is_hidden(row));
        let (rows, folders): (Vec<_>, Vec<_>) = open.unzip();
        let mut rows = rows;
        if self.remote.own {
            self.viewing.show_places(&mut rows);
        }
        let mut page = json!({"items":rows});
        self.viewing.redact(&mut page);
        let rows = page["items"].as_array().cloned().unwrap_or_default();
        self.remember(rows.iter().cloned().zip(folders).collect())?;
        Ok(RemotePage {
            rows,
            next,
            missing: None,
            missing_count: 0,
        })
    }

    fn remember(&mut self, fresh: Vec<(Value, Option<(Uuid, Uuid)>)>) -> Result<(), Failure> {
        let fresh = fresh
            .into_iter()
            .map(|(row, folder)| (row, Source::listed(folder)));
        self.remote
            .catalogue
            .keep_copies(Shelf::Offered, fresh.collect(), OFFERED, &self.viewing)
    }

    /// Ask the server for a title when something was refused that it may be in. It listed the title
    /// before that. A folder is known here to be open or not.
    fn still_listed(
        &mut self,
        server: &Server,
        policy: &Visibility,
        item: Uuid,
        id: &str,
    ) -> Result<(), Failure> {
        let copy = self.remote.catalogue.copy(id);
        if !self.remote.refused || copy.is_some_and(|copy| !copy.is_unsure()) {
            return Ok(());
        }
        let shelves = [&self.remote.catalogue, &self.catalogue];
        let folder = shelves.into_iter().any(|shelf| {
            let row = shelf.artwork_row(id);
            row.is_some_and(|row| row["folder"] == true)
        });
        if folder {
            let open = self.libraries.is_open_somewhere(item);
            return open.then_some(()).ok_or(Failure::InvalidRequest);
        }
        let private = self.viewing.private;
        let row = server.item(item).and_then(|mut row| {
            if private {
                row["UserData"] = Value::Null; // no trace of what was watched
            }
            allowed(server, policy, item, &row)
        });
        match row {
            Ok(row) => self.offer(vec![(row, None)], None).map(drop),
            Err(Failure::Denied | Failure::NotListed) => {
                self.remote.catalogue.forget_copy(id);
                self.catalogue.forget_copy(id);
                Err(Failure::InvalidRequest)
            }
            Err(error) => Err(error),
        }
    }

    /// The answer of one library among others, or why it is missing: the server refuses it, has it no
    /// more, or fails on it. What concerns the whole account or the whole server ends the list.
    fn of_library<T>(
        &mut self,
        server: &Server,
        root: Uuid,
        answer: Result<T, Failure>,
    ) -> Result<Result<T, Failure>, Failure> {
        match &answer {
            Err(Failure::Denied) => self.libraries.refuse(root, &*server.visibility()?),
            // It hangs. It is not asked for anything else now, and what was found is shown.
            Err(Failure::Unavailable) if turn_is_over() => {}
            // When it is away, the others would not answer either.
            Err(Failure::Unavailable) => server.account()?,
            Err(Failure::InvalidReply) | Ok(_) => {}
            Err(_) => return answer.map(Ok),
        }
        Ok(answer)
    }

    fn remote<T>(
        &mut self,
        work: impl FnOnce(&mut Self, &Arc<Server>, &Visibility) -> Result<T, Failure>,
    ) -> Result<T, RemoteFailure> {
        let Session::Ready(server) = &self.session else {
            return Err(RemoteFailure::SignedOut);
        };
        if server.stopped() {
            return Err(RemoteFailure::SignedOut); // `logout` has not had its turn
        }
        // Before the player's own policy check nothing may be listed.
        match self.scope {
            Scope::Configured => {}
            // The policy did not get through. The account is still signed in.
            Scope::Closed if self.policy_refused => return Err(Failure::AccountClosed.into()),
            Scope::Closed => return Err(Failure::Unavailable.into()),
            _ => return Err(RemoteFailure::SignedOut),
        }
        let server = Arc::clone(server);
        let policy = server.visibility().map_err(RemoteFailure::from)?;
        self.libraries.issue(&policy);
        let result = work(self, &server, &policy);
        let closed = self.close_refused();
        if !closed.is_empty() {
            self.remote.untold.extend(closed);
            self.news.grow(); // the window shows it still
        }
        if server.stopped() {
            // The viewer signed out meanwhile. The account stays for `logout`, as in `request`.
            return Err(RemoteFailure::SignedOut);
        }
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

impl RemoteFailure {
    /// What a phone is told of a server that does not answer.
    pub(crate) fn away() -> &'static str {
        Failure::Unavailable.message()
    }
}

impl From<Failure> for RemoteFailure {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Expired => Self::SignedOut,
            Failure::InvalidRequest => Self::Unknown,
            Failure::Denied => Self::Refused(failure.message()),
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
