//! All episodes of the show that an episode belongs to, for a phone that controls what plays.
use super::{RemoteFailure, RemotePage};
use crate::jellyfin::visibility::Visibility;
use crate::jellyfin::{Failure, Jellyfin, Server, discover};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const PAGE: usize = 200;
/// More than the longest shows have. A phone gets the list in one piece.
const MOST: usize = 1600;
/// A description is a page long, and nobody reads hundreds of them.
const FIELDS: &str = "CustomRating,Genres,MediaSourceCount,ParentId,ProviderIds,Tags";

fn uuid(row: &Value, key: &str) -> Option<Uuid> {
    Uuid::try_parse(row[key].as_str()?).ok()
}

impl Jellyfin {
    /// In the order of the server, and the name of the show. Empty for what is no episode.
    pub(crate) fn remote_episodes(
        &mut self,
        item: Uuid,
    ) -> Result<(Option<String>, RemotePage), RemoteFailure> {
        self.remote(|me, server, policy| {
            policy.folders().require_list_or_fallback()?;
            let none = RemotePage {
                rows: Vec::new(),
                next: None,
                missing: None,
                missing_count: 0,
            };
            let current = server.item(item)?;
            let series = uuid(&current, "SeriesId");
            let Some(series) = series.filter(|_| current["Type"] == "Episode") else {
                return Ok((None, none));
            };
            policy.prepare_shelf(server, [&current])?;
            if uuid(&current, "Id") != Some(item) || !policy.permits(&current) {
                return Err(Failure::InvalidRequest);
            }
            let rows = of_series(server, series, me.viewing.private)?;
            prove(server, policy, &rows)?;
            let mut seen = HashSet::new();
            let listed = rows
                .iter()
                .filter(|row| uuid(row, "Id").is_some_and(|id| seen.insert(id)))
                .filter(|row| policy.permits(row))
                .filter_map(|row| {
                    let root = policy.proven_root(uuid(row, "Id")?);
                    let episode = discover::project(row, true, policy)?;
                    Some((episode, root.map(|root| (root, root))))
                })
                .collect();
            let name = current["SeriesName"].as_str().map(str::to_owned);
            Ok((name, me.offer(listed, None)?))
        })
    }
}

fn of_series(server: &Server, series: Uuid, private: bool) -> Result<Vec<Value>, Failure> {
    let path = format!("/Shows/{}/Episodes", series.simple());
    let mut found: Vec<Value> = Vec::new();
    while found.len() < MOST {
        let start = found.len().to_string();
        let mut reply = server.get(
            &path,
            &[
                ("isMissing", "false"),
                ("enableUserData", if private { "false" } else { "true" }),
                ("fields", FIELDS),
                ("startIndex", &start),
                ("limit", &PAGE.to_string()),
            ],
        )?;
        let Value::Array(rows) = reply["Items"].take() else {
            return Err(Failure::InvalidReply);
        };
        let is_last = rows.len() < PAGE;
        found.extend(rows);
        if is_last {
            break;
        }
    }
    found.truncate(MOST);
    found.retain(|row| row["Type"] == "Episode" && uuid(row, "SeriesId") == Some(series));
    Ok(found)
}

/// The server can gather a show from several libraries, so each folder is asked about, and one
/// episode answers for those that lie beside it.
fn prove(server: &Server, policy: &Visibility, rows: &[Value]) -> Result<(), Failure> {
    if policy.folders().needs_proof() {
        return policy.prepare_shelf(server, rows);
    }
    let mut first: HashMap<Uuid, &Value> = HashMap::new();
    for row in rows {
        if let Some(folder) = uuid(row, "ParentId") {
            first.entry(folder).or_insert(row);
        }
    }
    policy.prepare_shelf(server, first.values().copied())?;
    for row in rows {
        let beside = uuid(row, "ParentId").and_then(|folder| first.get(&folder));
        let root = beside.and_then(|first| policy.proven_root(uuid(first, "Id")?));
        if let Some(root) = root {
            policy.remember_child(row, root);
        }
    }
    Ok(())
}
