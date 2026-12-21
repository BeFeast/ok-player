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
    #[serde(default)]
    checked_at: u64,
    #[serde(default)]
    seen_revision: u32,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Grant {
    fn unseen(&self) -> bool {
        self.progress.state == Stage::Available && self.progress.revision != self.seen_revision
    }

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
    fn unseen_releases(&self) -> Vec<Progress> {
        self.history
            .iter()
            .filter(|g| g.unseen())
            .map(|g| g.progress.clone())
            .collect()
    }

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
            checked_at: 0,
            seen_revision: 0,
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
    /// Check at most three saved receipts per half hour, oldest check first.
    /// Reserve the batch before I/O so rapid activations, offline launches and
    /// concurrent windows cannot generate a burst. Never submit a pending draft.
    pub fn release_notices(&self) -> Result<Vec<Progress>, &'static str> {
        // A player that has never sent feedback needs no state or lock file.
        if !self.path.try_exists().map_err(|_| super::LOCAL_ERROR)? {
            return Ok(Vec::new());
        }
        let batch = {
            let _lock = self.lock()?;
            let mut state = self.read()?;
            if state.draft.is_some() || state.history.is_empty() {
                return Ok(Vec::new());
            }
            let time = now();
            if state
                .history
                .iter()
                .any(|g| g.checked_at <= time && time - g.checked_at < 1800)
            {
                return Ok(state.unseen_releases());
            }
            let mut grants: Vec<_> = state
                .history
                .iter_mut()
                .filter(|g| g.progress.state != Stage::Verified)
                .collect();
            grants.sort_by_key(|g| g.checked_at);
            let batch: Vec<_> = grants
                .into_iter()
                .take(3)
                .map(|g| {
                    g.checked_at = time;
                    g.progress.issue_number
                })
                .collect();
            if batch.is_empty() {
                return Ok(Vec::new());
            }
            self.save(&state)?;
            batch
        };
        for issue in batch {
            // Each request rechecks local ownership before and after network I/O.
            // An error keeps the previous progress and never answers a report.
            let _ = self.refresh_progress(issue);
        }
        Ok(self.read()?.unseen_releases())
    }

    /// Only the foreground presenter can acknowledge what it actually showed.
    /// Forget, a newer release or a concurrent answer must win over a late ack.
    pub fn releases_seen(&self, shown: &[Progress]) -> Result<(), &'static str> {
        if !shown.iter().any(|p| p.state == Stage::Available) {
            return Ok(());
        }
        let _lock = self.lock()?;
        let mut state = self.read()?;
        let mut changed = false;
        for grant in &mut state.history {
            if grant.unseen() && shown.contains(&grant.progress) {
                grant.seen_revision = grant.progress.revision;
                changed = true;
            }
        }
        if changed {
            self.save(&state)?;
        }
        Ok(())
    }

    /// Explicit refresh bypasses the automatic check interval.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_checks_rotate_after_an_outage_without_touching_verified_reports() {
        let dir = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let outbox = Outbox::loopback(dir.path(), listener.local_addr().unwrap().port());
        drop(listener);
        let mut state = State::default();
        for issue in 1..=5 {
            state.history.push(Grant {
                report_id: Uuid::new_v4(),
                ticket: "b".repeat(64),
                created: now(),
                progress: Progress {
                    issue_number: issue,
                    state: if issue == 1 {
                        Stage::Verified
                    } else {
                        Stage::Received
                    },
                    revision: if issue == 1 { 3 } else { 0 },
                    version: (issue == 1).then(|| "1.2.3".to_owned()),
                },
                checked_at: 0,
                seen_revision: 0,
            });
        }
        outbox.save(&state).unwrap();
        assert!(outbox.release_notices().unwrap().is_empty());
        let mut state = outbox.read().unwrap();
        assert_eq!(
            state.history.iter().filter(|g| g.checked_at != 0).count(),
            3
        );
        assert_eq!(state.history[0].checked_at, 0);
        assert_eq!(state.history[4].checked_at, 0);
        for grant in &mut state.history {
            grant.checked_at = grant.checked_at.saturating_sub(1801);
        }
        outbox.save(&state).unwrap();
        assert!(outbox.release_notices().unwrap().is_empty());
        let current = outbox.read().unwrap();
        assert_eq!(current.history[0].checked_at, 0);
        assert!(current.history[4].checked_at > 0);
    }
}
