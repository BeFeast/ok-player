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
pub(super) struct Queue {
    ready: Vec<Entry>,
    // A transient failure leaves this tail out of playback, display and playlist exports.
    waiting: Vec<Entry>,
}

impl Queue {
    pub(super) fn needs_retry(&self) -> bool {
        !self.waiting.is_empty()
    }

    pub(super) fn recheck(&mut self, server: &Server) -> Result<(), Failure> {
        let policy = server.visibility()?;
        self.ready.append(&mut self.waiting);
        let mut allowed = HashSet::new();
        let mut checked = self.ready.len();
        for (index, entry) in self.ready.iter().enumerate() {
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
                Err(Failure::Unavailable | Failure::RateLimited) => {
                    checked = index;
                    break;
                }
                Err(_) => {}
            }
        }
        self.waiting = self.ready.split_off(checked);
        self.ready
            .retain(|entry| Uuid::parse_str(&entry.id).is_ok_and(|id| allowed.contains(&id)));
        Ok(())
    }

    pub(super) fn entries(&self) -> &[Entry] {
        &self.ready
    }

    pub(super) fn next(&self, expected: &str) -> Result<&Entry, Failure> {
        self.ready
            .first()
            .filter(|entry| entry.id == expected)
            .ok_or(Failure::InvalidRequest)
    }

    pub(super) fn remove(&mut self, id: &str) -> Value {
        self.waiting.retain(|entry| entry.id != id);
        self.ready.retain(|entry| entry.id != id);
        self.rows()
    }

    /// The titles that came from these folders.
    pub(super) fn titles_in(&self, closed: &HashSet<(Uuid, Uuid)>) -> HashSet<String> {
        let entries = self
            .ready
            .iter()
            .chain(&self.waiting)
            .filter(|entry| entry.source.touches(closed));
        entries.map(|entry| entry.id.clone()).collect()
    }

    pub(super) fn rows(&self) -> Value {
        json!(
            self.ready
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
        for entries in [&mut self.ready, &mut self.waiting] {
            entries.retain_mut(|entry| {
                !titles.contains(&entry.id) || entry.source.survives(closed, catalogue, &entry.id)
            });
        }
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
        if self.ready.len() + self.waiting.len() >= 100
            && !self
                .ready
                .iter()
                .chain(&self.waiting)
                .any(|entry| entry.id == id)
        {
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
        self.waiting.retain(|entry| entry.id != id);
        self.ready.retain(|entry| entry.id != id);
        self.ready.insert(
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
