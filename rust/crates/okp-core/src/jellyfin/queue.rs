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
use uuid::Uuid;

pub(super) struct Entry {
    pub(super) row: Value,
    source: Source,
    pub(super) id: String,
    pub(super) version: String,
    pub(super) selection: Selection,
}

#[derive(Default)]
pub(super) struct Queue(Vec<Entry>);

impl Queue {
    pub(super) fn recheck(&mut self, server: &Server) -> Result<(), Failure> {
        let policy = server.visibility()?;
        let mut allowed = HashSet::new();
        // A row that could not be checked keeps its slot, in its place. It
        // opens on a later recheck, and the rows behind it are still checked.
        let mut unchecked = HashSet::new();
        for entry in &self.0 {
            let Ok(id) = Uuid::parse_str(&entry.id) else {
                continue;
            };
            match server
                .item(id)
                .and_then(|row| super::allowed(server, &policy, id, &row))
            {
                Ok(_) => {
                    allowed.insert(id);
                }
                Err(error @ (Failure::Expired | Failure::AccountClosed)) => return Err(error),
                Err(Failure::Unavailable | Failure::RateLimited) => break,
                Err(_) => {
                    if policy.ancestry_unchecked(id) {
                        unchecked.insert(id);
                    }
                }
            }
        }
        self.0.retain(|entry| {
            Uuid::parse_str(&entry.id)
                .is_ok_and(|id| allowed.contains(&id) || unchecked.contains(&id))
        });
        Ok(())
    }

    pub(super) fn entries(&self) -> &[Entry] {
        &self.0
    }

    pub(super) fn next(&self, expected: &str) -> Result<&Entry, Failure> {
        self.0
            .first()
            .filter(|entry| entry.id == expected)
            .ok_or(Failure::InvalidRequest)
    }

    pub(super) fn remove(&mut self, id: &str) -> Value {
        self.0.retain(|entry| entry.id != id);
        self.rows()
    }

    /// The titles that came from these folders.
    pub(super) fn titles_in(&self, closed: &HashSet<(Uuid, Uuid)>) -> HashSet<String> {
        let entries = self.0.iter().filter(|entry| entry.source.touches(closed));
        entries.map(|entry| entry.id.clone()).collect()
    }

    pub(super) fn rows(&self) -> Value {
        json!(self.0.iter().map(|entry| &entry.row).collect::<Vec<_>>())
    }

    /// These folders are closed, and `titles` are what they have listed.
    pub(super) fn revoke_folders(
        &mut self,
        closed: &HashSet<(Uuid, Uuid)>,
        titles: &HashSet<String>,
        catalogue: &Catalogue,
    ) {
        // Preserve unrelated titles, including queued searches no longer on screen.
        self.0.retain_mut(|entry| {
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
        if self.0.len() >= 100 && !self.0.iter().any(|entry| entry.id == id) {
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
        self.0.retain(|entry| entry.id != id);
        self.0.insert(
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
