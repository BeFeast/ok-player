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
    /// Original position when held across a policy refusal, so deferred rows return in order.
    slot: Option<(u64, usize)>,
}

#[derive(Default)]
pub(super) struct Queue {
    entries: Vec<Entry>,
    retry_after: Option<Instant>,
}

impl Queue {
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn retry_wait_active(&self) -> bool {
        self.retry_after.is_some_and(|until| Instant::now() < until)
    }

    pub(super) fn clear_retry_wait(&mut self) {
        self.retry_after = None;
    }

    /// Hold `prior` entries across a refusal or policy change, preserving original relative order.
    pub(super) fn hold_into(mut prior: Self, held: &mut Option<Self>, next_generation: &mut u64) {
        match held {
            None => {
                if !prior.entries.is_empty() {
                    *next_generation = next_generation.wrapping_add(1);
                    let generation = *next_generation;
                    for (index, entry) in prior.entries.iter_mut().enumerate() {
                        entry.slot = Some((generation, index));
                    }
                }
                *held = Some(prior);
            }
            Some(existing) => {
                existing.merge_ordered(prior.entries);
            }
        }
    }

    /// Recheck held entries against the current policy.
    /// Verified rows are returned to merge into the live queue; unchecked rows stay here in order.
    /// Only `Expired` and `AccountClosed` fail and close the library.
    pub(super) fn recheck(&mut self, server: &Server) -> Result<Vec<Entry>, Failure> {
        if self.retry_wait_active() {
            return Ok(Vec::new());
        }
        self.retry_after = None;
        let policy = server.visibility()?;
        super::server::in_turn(server.patience, || {
            let mut verified = Vec::new();
            let mut remaining = Vec::new();
            let mut iter = std::mem::take(&mut self.entries).into_iter();
            while let Some(entry) = iter.next() {
                if super::server::turn_is_over() {
                    remaining.push(entry);
                    remaining.extend(iter);
                    break;
                }
                let Ok(id) = Uuid::parse_str(&entry.id) else {
                    continue;
                };
                match server.recheck_item(id).and_then(|row| {
                    super::allowed(server, &policy, id, &row).map_err(|error| (error, None))
                }) {
                    Ok(_) => verified.push(entry),
                    Err((Failure::NotListed | Failure::Denied, _)) => {}
                    Err((error @ (Failure::Expired | Failure::AccountClosed), _)) => {
                        let mut restored = Self::default();
                        restored.merge_ordered(verified);
                        restored.merge_ordered(remaining);
                        restored.merge_ordered(std::iter::once(entry).chain(iter));
                        self.entries = restored.entries;
                        return Err(error);
                    }
                    // HTTP 500 / malformed reply affects only this row; keep checking the rest.
                    Err((Failure::InvalidReply, _)) => remaining.push(entry),
                    // 429 / 503 / timeout stops this round without querying remaining rows.
                    Err((Failure::RateLimited | Failure::Unavailable, retry_after)) => {
                        if let Some(delay) = retry_after.filter(|delay| !delay.is_zero()) {
                            self.retry_after = Some(Instant::now() + delay);
                        }
                        remaining.push(entry);
                        remaining.extend(iter);
                        break;
                    }
                    Err((_, _)) => remaining.push(entry),
                }
            }
            self.entries = remaining;
            Ok(verified)
        })
    }

    /// Merge verified or re-held entries back in their original relative positions.
    pub(super) fn merge_ordered(&mut self, incoming: impl IntoIterator<Item = Entry>) {
        for entry in incoming {
            if self.entries.iter().any(|existing| existing.id == entry.id) {
                continue;
            }
            let position = entry.slot.and_then(|(generation, slot)| {
                self.entries
                    .iter()
                    .position(|existing| {
                        existing
                            .slot
                            .is_some_and(|(g, s)| g == generation && s > slot)
                    })
                    .or_else(|| {
                        self.entries
                            .iter()
                            .rposition(|existing| {
                                existing
                                    .slot
                                    .is_some_and(|(g, s)| g == generation && s < slot)
                            })
                            .map(|index| index + 1)
                    })
            });
            match position {
                Some(index) => self.entries.insert(index, entry),
                None => self.entries.push(entry),
            }
        }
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
                slot: None,
            },
        );
        Ok(json!({"queued":self.rows()}))
    }
}
