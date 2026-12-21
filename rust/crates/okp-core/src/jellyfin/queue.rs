//! Only user-chosen titles and edition pins live here. Do not retain decoder
//! handoffs (single use, 60-second expiry) or put them in a saved playlist.
use super::{
    Catalogue, Failure, Server,
    direct::options::{self, Selection},
    field,
};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) struct Entry {
    pub(super) row: Value,
    folder_only: bool,
    pub(super) id: String,
    pub(super) version: String,
    pub(super) selection: Selection,
}

#[derive(Default)]
pub(super) struct Queue(Vec<Entry>);

impl Queue {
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
        json!(self.0.iter().map(|entry| &entry.row).collect::<Vec<_>>())
    }

    pub(super) fn revoke_folders(&mut self, catalogue: &Catalogue) -> Value {
        // Preserve unrelated titles, including queued searches no longer on screen.
        self.0
            .retain(|entry| !entry.folder_only || catalogue.row(&entry.id).is_ok());
        json!(self.0.iter().map(|entry| &entry.row).collect::<Vec<_>>())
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
                let (versions, multiple) = options::details(server, item)?;
                let [source] = versions.as_slice() else {
                    return Err(Failure::NoDirectPlay);
                };
                if multiple {
                    return Err(Failure::NoDirectPlay);
                }
                let pin = Selection::pin(field(source, "revision")?.to_owned());
                (field(source, "id")?.to_owned(), pin)
            }
            _ => return Err(Failure::InvalidRequest),
        };
        self.0.retain(|entry| entry.id != id);
        self.0.insert(
            0,
            Entry {
                row: row.clone(),
                folder_only: catalogue.folder_only(&id),
                id,
                version,
                selection,
            },
        );
        Ok(json!({"queued":self.0.iter().map(|entry| &entry.row).collect::<Vec<_>>()}))
    }
}
