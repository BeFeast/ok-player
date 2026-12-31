//! Only user-chosen titles and edition pins live here. Do not retain decoder
//! handoffs (single use, 60-second expiry) or put them in a saved playlist.
use super::{
    Catalogue, Failure, Server,
    direct::options::{self, Selection},
    discover::Source,
    field,
};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::Instant;
use uuid::Uuid;

pub(super) struct Entry {
    pub(super) row: Value,
    source: Source,
    pub(super) id: String,
    pub(super) version: String,
    pub(super) selection: Selection,
}

#[derive(Default)]
pub(super) struct Queue {
    entries: Vec<Entry>,
    retry_after: Option<(Instant, bool)>,
}

impl Queue {
    pub(super) fn retry_wait(&self) -> Option<Failure> {
        let (until, rate_limited) = self.retry_after?;
        (Instant::now() < until).then_some(if rate_limited {
            Failure::RateLimited
        } else {
            Failure::Unavailable
        })
    }

    pub(super) fn recheck(&mut self, server: &Server) -> Result<(), Failure> {
        if let Some(error) = self.retry_wait() {
            return Err(error);
        }
        self.retry_after = None;
        let policy = server.visibility()?;
        let mut allowed = HashSet::new();
        super::server::in_turn(server.patience, || {
            for entry in &self.entries {
                if super::server::turn_is_over() {
                    return Err(Failure::Unavailable);
                }
                let Ok(id) = Uuid::parse_str(&entry.id) else {
                    continue;
                };
                match server.recheck_item(id).and_then(|row| {
                    super::allowed(server, &policy, id, &row).map_err(|error| (error, None))
                }) {
                    Ok(_) => {
                        allowed.insert(id);
                    }
                    Err((Failure::NotListed | Failure::Denied, _)) => {}
                    // Keep the held queue intact until every title has a definite answer.
                    Err((error, retry_after)) => {
                        if matches!(error, Failure::RateLimited | Failure::Unavailable)
                            && let Some(delay) = retry_after.filter(|delay| !delay.is_zero())
                        {
                            self.retry_after = Some((
                                Instant::now() + delay,
                                matches!(error, Failure::RateLimited),
                            ));
                        }
                        return Err(error);
                    }
                }
            }
            Ok(())
        })?;
        self.entries
            .retain(|entry| Uuid::parse_str(&entry.id).is_ok_and(|id| allowed.contains(&id)));
        Ok(())
    }

    pub(super) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub(super) fn next(&self, expected: &str) -> Result<&Entry, Failure> {
        self.entries
            .first()
            .filter(|entry| entry.id == expected)
            .ok_or(Failure::InvalidRequest)
    }

    pub(super) fn remove(&mut self, id: &str) -> Value {
        self.entries.retain(|entry| entry.id != id);
        self.rows()
    }

    /// The titles that came from these folders.
    pub(super) fn titles_in(&self, closed: &HashSet<(Uuid, Uuid)>) -> HashSet<String> {
        let entries = self
            .entries
            .iter()
            .filter(|entry| entry.source.touches(closed));
        entries.map(|entry| entry.id.clone()).collect()
    }

    pub(super) fn rows(&self) -> Value {
        json!(
            self.entries
                .iter()
                .map(|entry| &entry.row)
                .collect::<Vec<_>>()
        )
    }

    /// These folders are closed, and `titles` are what they have listed.
    pub(super) fn revoke_folders(
        &mut self,
        closed: &HashSet<(Uuid, Uuid)>,
        titles: &HashSet<String>,
        catalogue: &Catalogue,
    ) {
        // Preserve unrelated titles, including queued searches no longer on screen.
        self.entries.retain_mut(|entry| {
            !titles.contains(&entry.id) || entry.source.survives(closed, catalogue, &entry.id)
        });
    }

    pub(super) fn insert(
        &mut self,
        server: &Server,
        catalogue: &Catalogue,
        id: String,
        version: Option<String>,
        selection: Option<Selection>,
    ) -> Result<Value, Failure> {
        let row = catalogue.row(&id)?;
        if self.entries.len() >= 100 && !self.entries.iter().any(|entry| entry.id == id) {
            return Err(Failure::InvalidRequest);
        }
        let (version, selection) = match (version, selection) {
            (Some(version), Some(selection)) => (version, selection),
            (None, None) => {
                let item = Uuid::parse_str(&id).map_err(|_| Failure::InvalidRequest)?;
                let source = options::only_edition(server, item)?;
                let pin = Selection::pin(field(&source, "revision")?.to_owned());
                (field(&source, "id")?.to_owned(), pin)
            }
            _ => return Err(Failure::InvalidRequest),
        };
        self.entries.retain(|entry| entry.id != id);
        self.entries.insert(
            0,
            Entry {
                row: row.clone(),
                source: catalogue.source(&id),
                id,
                version,
                selection,
            },
        );
        Ok(json!({"queued":self.rows()}))
    }
}
