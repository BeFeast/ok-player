//! Device-local credentials for anonymous feedback. Shells see only progress.
use super::{Outbox, Receipt, State};
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const RETENTION: u64 = 90 * 24 * 3600;
const MAX_GRANTS: usize = 100;
const UNAVAILABLE: &str = "Feedback status is unavailable. Refresh before answering.";
const CHANGED: &str = "Feedback status changed. Refresh before answering.";

#[derive(Deserialize)]
pub(super) struct WireReceipt {
    #[serde(flatten)]
    pub receipt: Receipt,
    // A missing or malformed optional capability must not invalidate a
    // confirmed creation and trigger another attempt.
    pub ticket: Option<serde_json::Value>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    Received,
    InProgress,
    Available,
    Verified,
    Returned,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Progress {
    pub issue_number: u64,
    pub state: Stage,
    pub revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

impl Progress {
    fn valid(&self) -> bool {
        // pomoi stores issue_number as PostgreSQL bigint and reads it as Go int64.
        if self.issue_number == 0 || self.issue_number > i64::MAX as u64 {
            return false;
        }
        match self.state {
            Stage::Received => self.revision == 0 && self.version.is_none(),
            Stage::InProgress => self.revision > 0 && self.version.is_none(),
            _ => {
                self.revision > 0
                    && self.version.as_ref().is_some_and(|v| {
                        !v.is_empty()
                            && v.len() <= 64
                            && v.as_bytes()[0].is_ascii_alphanumeric()
                            && v.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b".+_-".contains(&b))
                    })
            }
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Grant {
    report_id: Uuid,
    ticket: String,
    created: u64,
    pub progress: Progress,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Grant {
    fn valid(&self, time: u64) -> bool {
        self.created > 0
            && self.created <= time
            && time - self.created < RETENTION
            && self.report_id.get_version_num() == 4
            && self.report_id.get_variant() == uuid::Variant::RFC4122
            && self.ticket.len() == 64
            && self
                .ticket
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && self.progress.valid()
            && self.allows_version(&self.progress)
    }

    fn allows_version(&self, progress: &Progress) -> bool {
        progress
            .version
            .as_ref()
            .is_none_or(|v| v != &self.ticket && v != &self.report_id.to_string())
    }
}

impl State {
    pub(super) fn prune_history(&mut self) {
        let time = now();
        self.history
            .retain(|g| g.valid(time) && Some(g.report_id) != self.install_id);
        self.history.truncate(MAX_GRANTS);
    }

    pub(super) fn remember(&mut self, response: WireReceipt, report_id: Uuid) -> Receipt {
        let WireReceipt {
            mut receipt,
            ticket,
        } = response;
        // A legacy service may acknowledge the issue without offering private access.
        let Some(ticket) = ticket else { return receipt };
        let grant = Grant {
            report_id,
            ticket: ticket.as_str().unwrap_or_default().to_owned(),
            created: now(),
            progress: Progress {
                issue_number: receipt.issue_number,
                state: Stage::Received,
                revision: 0,
                version: None,
            },
        };
        if !grant.valid(grant.created) {
            receipt.history_warning =
                Some("My Feedback could not save private access. Keep the issue link.");
        } else if let Some(saved) = self
            .history
            .iter()
            .find(|g| g.progress.issue_number == receipt.issue_number || g.report_id == report_id)
        {
            // An exact replay must not reset a release the tester already saw.
            if saved.report_id != report_id
                || saved.ticket != grant.ticket
                || saved.progress.issue_number != receipt.issue_number
            {
                receipt.history_warning = Some(
                    "My Feedback kept the earlier receipt because the new one conflicts. Keep the issue link.",
                );
            }
        } else {
            self.history.insert(0, grant);
            self.history.truncate(MAX_GRANTS);
        }
        receipt
    }
}

impl Outbox {
    /// Read only on explicit refresh. Opening a draft never contacts the service.
    pub fn refresh_progress(&self, issue: u64) -> Result<Progress, &'static str> {
        self.progress(issue, None)
    }

    /// Bind the answer to the exact release shown to this device.
    pub fn answer(&self, shown: &Progress, fixed: bool) -> Result<Progress, &'static str> {
        self.progress(shown.issue_number, Some((shown, fixed)))
    }

    /// Remove local access without deleting a report or changing its tracker state.
    pub fn forget_receipt(&self, issue: u64) -> Result<(), &'static str> {
        let _lock = self.lock()?;
        let mut state = self.read()?;
        state.history.retain(|g| g.progress.issue_number != issue);
        self.save(&state)
    }

    fn progress(
        &self,
        issue: u64,
        answer: Option<(&Progress, bool)>,
    ) -> Result<Progress, &'static str> {
        let state = self.read()?;
        let grant = state
            .history
            .iter()
            .find(|g| g.progress.issue_number == issue)
            .ok_or(UNAVAILABLE)?;
        let mut body = serde_json::json!({
            "report_id": grant.report_id, "ticket": grant.ticket, "action": "status",
        });
        if let Some((shown, fixed)) = answer {
            if shown.state != Stage::Available || shown != &grant.progress {
                return Err(CHANGED);
            }
            body["action"] = if fixed { "verified" } else { "returned" }.into();
            body["version"] = serde_json::json!(shown.version);
            body["revision"] = shown.revision.into();
        }
        let json = serde_json::to_vec(&body).map_err(|_| UNAVAILABLE)?;
        let response = self
            .agent(Duration::from_secs(12))
            .post(format!("{}/progress", self.endpoint))
            .header("Content-Type", "application/json")
            .header("Cache-Control", "no-store")
            .send(json.as_slice())
            .map_err(|_| UNAVAILABLE)?;
        match response.status().as_u16() {
            200 => (),
            409 => return Err(CHANGED),
            _ => return Err(UNAVAILABLE),
        }
        let mut bytes = Vec::new();
        response
            .into_body()
            .into_reader()
            .take(4097)
            .read_to_end(&mut bytes)
            .map_err(|_| UNAVAILABLE)?;
        let next: Progress = serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?;
        if bytes.len() > 4096
            || !next.valid()
            || next.issue_number != issue
            || !grant.allows_version(&next)
        {
            return Err(UNAVAILABLE);
        }
        if let Some((shown, fixed)) = answer {
            let expected = if fixed {
                Stage::Verified
            } else {
                Stage::Returned
            };
            if next.state != expected
                || next.version != shown.version
                || shown.revision.checked_add(1) != Some(next.revision)
            {
                return Err(CHANGED);
            }
        }

        // Network requests do not hold the outbox lock. A newer answer or a
        // local deletion in another window must win over a late response.
        let _lock = self.lock()?;
        let mut latest = self.read()?;
        let current = latest
            .history
            .iter_mut()
            .find(|g| {
                g.report_id == grant.report_id
                    && g.ticket == grant.ticket
                    && g.progress.issue_number == issue
            })
            .ok_or(UNAVAILABLE)?;
        if next.revision < current.progress.revision
            || (next.revision == current.progress.revision && next != current.progress)
        {
            return Err(CHANGED);
        }
        current.progress = next.clone();
        self.save(&latest)?;
        Ok(next)
    }
}

// A malformed optional receipt must not prevent recovery of an unrelated draft.
pub(super) fn read_grants<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Grant>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    let serde_json::Value::Array(rows) = value else {
        return Ok(Vec::new());
    };
    Ok(rows
        .into_iter()
        .take(MAX_GRANTS)
        .filter_map(|row| serde_json::from_value(row).ok())
        .collect())
}
