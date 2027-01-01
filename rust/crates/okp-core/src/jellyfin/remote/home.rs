//! The rows of a phone's Home beside Continue Watching: the next episodes, what is new, and films
//! like the last one that was watched. They keep to the rules of `remote_continue`: the phone of a
//! computer sees the main film library and the shows on its first screen, a device that lists for
//! itself every library that was chosen on it, and a Private Session tells nothing of what was seen.
use super::{RemoteFailure, RemotePage, library_ids};
use crate::jellyfin::libraries;
use crate::jellyfin::viewing::Marked;
use crate::jellyfin::visibility::Visibility;
use crate::jellyfin::{Failure, Jellyfin, Server, discover, field, fields, similar, turn_is_over};
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// Titles on one row.
const SHELF: usize = 24;
/// Rows of the server that are read at once, and how often for one library when a season or hidden
/// titles leave gaps.
const PAGE: usize = 36;
const PAGES: usize = 4;
/// Shows that were watched here and that the server has not heard of.
const SHOWS: usize = 6;
/// Films that similar ones are looked for, until one has some.
const SEEDS: usize = 3;

fn empty() -> RemotePage {
    RemotePage {
        rows: Vec::new(),
        next: None,
        missing: None,
        missing_count: 0,
    }
}

fn uuid(row: &Value, key: &str) -> Option<Uuid> {
    Uuid::try_parse(row[key].as_str()?).ok()
}

/// What concerns the account, or a turn that is over, ends a row. Anything else leaves a gap.
fn ends(error: &Failure) -> bool {
    matches!(error, Failure::Expired | Failure::AccountClosed) || turn_is_over()
}

impl Jellyfin {
    /// The episode after the last one that was watched, one for each show.
    pub(crate) fn remote_next(&mut self) -> Result<RemotePage, RemoteFailure> {
        self.remote(|me, server, policy| {
            policy.folders().require_list_or_fallback()?;
            if me.viewing.private {
                return Ok(empty());
            }
            let mut missing = None;
            let mut shows: Vec<(Uuid, Value, Uuid)> = Vec::new();
            for root in library_ids(policy, "tvshows") {
                let open = me.libraries.try_shut(server, root);
                let found = open.and_then(|()| next_episodes(server, policy, root));
                match me.of_library(server, root, found)? {
                    Ok(found) => {
                        shows.extend(found.into_iter().map(|(show, row)| (show, row, root)))
                    }
                    Err(why) => missing = Some(why),
                }
            }
            let mut here = Vec::new();
            if me.remote.own {
                // The server does not know what was seen here, so it still offers that.
                let seen = me.viewing.seen_here();
                shows.retain(|(_, row, _)| uuid(row, "id").is_some_and(|id| !seen.contains(&id)));
                here = me.next_after_here(server, policy)?;
            }
            let number = |row: &Value| (row["season"].as_u64(), row["episode"].as_u64());
            let mut rows = Vec::new();
            let mut named = HashSet::new();
            for (show, row) in here {
                // Somebody went on with it on another device, farther than here.
                let farther = shows
                    .iter()
                    .find(|(other, next, _)| *other == show && number(next) > number(&row));
                let row = farther.map_or(row, |(_, next, _)| next.clone());
                if named.insert(show) {
                    let root = uuid(&row, "id").and_then(|item| policy.proven_root(item));
                    rows.push((row, root.map(|root| (root, root))));
                }
            }
            for (show, row, root) in shows {
                if named.insert(show) {
                    rows.push((row, Some((root, root))));
                }
            }
            if let Some(why) = missing.filter(|_| rows.is_empty()) {
                return Err(why);
            }
            rows.truncate(SHELF);
            me.offer(rows, None)
        })
    }

    /// The episodes that follow those watched last on this device, one for each show. One that was not
    /// seen to its end is in Continue Watching, and nothing follows it yet.
    fn next_after_here(
        &mut self,
        server: &Server,
        policy: &Visibility,
    ) -> Result<Vec<(Uuid, Value)>, Failure> {
        let mut shows = HashSet::new();
        let mut next = Vec::new();
        for Marked { item, show, .. } in self.viewing.watched_here(server, policy)? {
            let Some(show) = show.filter(|show| shows.insert(*show)) else {
                continue;
            };
            if shows.len() > SHOWS || turn_is_over() {
                break;
            }
            let id = item.simple().to_string();
            match self.viewing.following(server, policy, &id) {
                Ok(page) => next.extend(page["items"].get(0).map(|row| (show, row.clone()))),
                Err(error) if ends(&error) => return Err(error),
                Err(_) => {}
            }
        }
        Ok(next)
    }

    /// The newest films and, once for each show, the newest episode.
    pub(crate) fn remote_recent(&mut self) -> Result<RemotePage, RemoteFailure> {
        self.remote(|me, server, policy| {
            policy.folders().require_list_or_fallback()?;
            let mut missing = None;
            let mut found = Vec::new();
            for root in me.home_libraries(policy) {
                let open = me.libraries.try_shut(server, root);
                let titles = open.and_then(|()| me.newest(server, policy, root));
                match me.of_library(server, root, titles)? {
                    Ok(titles) => found.extend(titles),
                    Err(why) => missing = Some(why),
                }
            }
            if let Some(why) = missing.filter(|_| found.is_empty()) {
                return Err(why);
            }
            // The dates are in one form and in UTC, so they sort as text.
            found.sort_by(|(one, ..), (other, ..)| other.cmp(one));
            let mut works = HashSet::new();
            let rows = found
                .into_iter()
                .map(|(_, row, root)| (row, Some((root, root))));
            let rows = rows
                .filter(|(row, _)| {
                    let work = row["movieKey"].as_str().or(row["id"].as_str());
                    work.is_some_and(|work| works.insert(work.to_owned()))
                })
                .take(SHELF);
            me.offer(rows.collect(), None)
        })
    }

    fn home_libraries(&self, policy: &Visibility) -> Vec<Uuid> {
        let mut films = library_ids(policy, "movies");
        if !self.remote.own {
            films.truncate(1);
        }
        films.extend(library_ids(policy, "tvshows"));
        if self.remote.own {
            let rest = libraries::root_entries(policy);
            let rest = rest.iter().filter(|root| {
                libraries::holds_videos(root["collection"].as_str())
                    && root["collection"] != "boxsets"
            });
            let rest: Vec<_> = rest.filter_map(|root| uuid(root, "id")).collect();
            films.extend(rest.into_iter().filter(|root| policy.can_list(*root)));
            let mut seen = HashSet::new();
            films.retain(|root| seen.insert(*root));
        }
        films
    }

    /// Titles of one library with the date each came, without those that Continue Watching has.
    fn newest(
        &self,
        server: &Server,
        policy: &Visibility,
        root: Uuid,
    ) -> Result<Vec<(String, Value, Uuid)>, Failure> {
        let parent = root.simple().to_string();
        let what = format!("{},DateCreated", fields(true));
        let private = self.viewing.private;
        let hides = self.viewing.home_dismissals().unwrap_or_default();
        let mut shows = HashSet::new();
        let mut found = Vec::new();
        for page in 0..PAGES {
            let start = (page * PAGE).to_string();
            let reply = server.get(
                "/Items",
                &[
                    ("parentId", &parent),
                    ("recursive", "true"),
                    ("collapseBoxSetItems", "false"),
                    ("includeItemTypes", "Movie,Episode,Video"),
                    ("sortBy", "DateCreated"),
                    ("sortOrder", "Descending"),
                    ("enableUserData", if private { "false" } else { "true" }),
                    ("fields", &what),
                    ("startIndex", &start),
                    ("limit", &PAGE.to_string()),
                ],
            )?;
            let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
            let listed = &rows[..rows.len().min(PAGE)];
            policy.prepare_shelf(server, listed)?;
            for row in listed.iter().filter(|row| policy.permits(row)) {
                let Some(mut title) = discover::project(row, true, policy) else {
                    continue;
                };
                self.viewing.identify_home_item(&mut title, row);
                if self.remote.own {
                    self.viewing.show_places([&mut title]);
                }
                let begun = title["position"].as_f64() > Some(0.0) && title["played"] != true;
                if self.remote.catalogue.is_hidden(&title)
                    || discover::dismissed(&hides, &title)
                    || begun && !private
                    || uuid(row, "SeriesId").is_some_and(|show| !shows.insert(show))
                {
                    continue;
                }
                let date = row["DateCreated"].as_str().unwrap_or_default();
                found.push((date.to_owned(), title, root));
            }
            if found.len() >= SHELF || rows.len() < PAGE || turn_is_over() {
                break;
            }
        }
        found.truncate(SHELF);
        Ok(found)
    }

    /// Films like the last one that was watched, and its title. Without one there is nothing to say.
    pub(crate) fn remote_suggested(
        &mut self,
    ) -> Result<(Option<String>, RemotePage), RemoteFailure> {
        self.remote(|me, server, policy| {
            policy.folders().require_list_or_fallback()?;
            if me.viewing.private {
                return Ok((None, empty()));
            }
            let seen = if me.remote.own {
                me.viewing.seen_here()
            } else {
                HashSet::new()
            };
            for film in me.watched_films(server, policy)?.into_iter().take(SEEDS) {
                let (Some(id), Some(name)) = (film["id"].as_str(), film["title"].as_str()) else {
                    continue;
                };
                let found = match similar(server, policy, id, false) {
                    Ok(found) => found,
                    Err(error) if ends(&error) => return Err(error),
                    Err(_) => continue,
                };
                let mut works: HashSet<_> = film["movieKey"].as_str().into_iter().collect();
                let rows: Vec<_> = found
                    .iter()
                    .map(|(row, _)| row)
                    .filter(|row| {
                        row["id"] != film["id"]
                            && row["played"] != true
                            && row["position"] == 0.0
                            && uuid(row, "id").is_some_and(|id| !seen.contains(&id))
                            && !me.remote.catalogue.is_hidden(row)
                    })
                    .filter(|row| {
                        let work = row["movieKey"].as_str().or(row["id"].as_str());
                        work.is_some_and(|work| works.insert(work))
                    })
                    .map(|row| {
                        let root = uuid(row, "id").and_then(|item| policy.proven_root(item));
                        (row.clone(), root.map(|root| (root, root)))
                    })
                    .collect();
                if !rows.is_empty() {
                    let name = name.to_owned();
                    return me.offer(rows, None).map(|page| (Some(name), page));
                }
            }
            Ok((None, empty()))
        })
    }

    /// Films that were watched, here or anywhere, the last one first. Their titles are shown, so they
    /// keep to the same rules as a list.
    fn watched_films(
        &mut self,
        server: &Server,
        policy: &Visibility,
    ) -> Result<Vec<Value>, Failure> {
        let mut films: HashMap<Uuid, Value> = HashMap::new();
        let mut roots = library_ids(policy, "movies");
        if !self.remote.own {
            roots.truncate(1);
        }
        let mut missing = None;
        let any = !roots.is_empty();
        for root in roots {
            let parent = root.simple().to_string();
            let open = self.libraries.try_shut(server, root);
            let reply = open.and_then(|()| {
                server.get(
                    "/Items",
                    &[
                        ("parentId", &parent),
                        ("recursive", "true"),
                        ("collapseBoxSetItems", "false"),
                        ("includeItemTypes", "Movie"),
                        ("sortBy", "DatePlayed"),
                        ("sortOrder", "Descending"),
                        ("enableUserData", "true"),
                        ("fields", fields(true)),
                        ("limit", "12"),
                    ],
                )
            });
            let reply = match self.of_library(server, root, reply)? {
                Ok(reply) => reply,
                Err(why) => {
                    missing = Some(why);
                    continue;
                }
            };
            let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
            let watched = rows.iter().take(12);
            let watched: Vec<_> = watched
                .filter(|row| {
                    row["Type"] == "Movie" && field(&row["UserData"], "LastPlayedDate").is_ok()
                })
                .collect();
            policy.prepare_shelf(server, watched.iter().copied())?;
            for row in watched.into_iter().filter(|row| policy.permits(row)) {
                if let (Some(id), Some(mut film)) =
                    (uuid(row, "Id"), discover::project(row, true, policy))
                {
                    self.viewing.identify_home_item(&mut film, row);
                    films.insert(id, film);
                }
            }
        }
        if self.remote.own {
            self.viewing.show_places(films.values_mut());
            for Marked { item, row, show } in self.viewing.watched_here(server, policy)? {
                if show.is_none() && row["kind"] == "Movie" {
                    films.entry(item).or_insert(row);
                }
            }
        }
        if let Some(why) = missing.filter(|_| any && films.is_empty()) {
            return Err(why);
        }
        let hides = self.viewing.home_dismissals().unwrap_or_default();
        let mut films: Vec<_> = films.into_values().collect();
        films.retain(|film| {
            !self.remote.catalogue.is_hidden(film) && !discover::dismissed(&hides, film)
        });
        films.sort_by_key(|film| Reverse(film["lastPlayed"].as_u64()));
        Ok(films)
    }
}

/// What the server would go on with in the shows of one library.
fn next_episodes(
    server: &Server,
    policy: &Visibility,
    root: Uuid,
) -> Result<Vec<(Uuid, Value)>, Failure> {
    let reply = server.get(
        "/Shows/NextUp",
        &[
            ("parentId", &root.simple().to_string()),
            ("enableUserData", "true"),
            ("enableResumable", "false"),
            ("enableRewatching", "false"),
            ("disableFirstEpisode", "true"),
            ("fields", fields(true)),
            ("limit", &SHELF.to_string()),
        ],
    )?;
    let rows = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
    let rows = &rows[..rows.len().min(SHELF)];
    policy.prepare_shelf(server, rows)?;
    Ok(rows
        .iter()
        .filter(|row| row["Type"] == "Episode" && policy.permits(row))
        .filter_map(|row| {
            let show = uuid(row, "SeriesId")?;
            let next = discover::project(row, true, policy)?;
            (next["played"] != true && next["position"] == 0.0).then_some((show, next))
        })
        .collect())
}
