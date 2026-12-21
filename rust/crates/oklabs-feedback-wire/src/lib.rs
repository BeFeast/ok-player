//! Offline-compatible contract for native pomoi clients.
//! HTTP runtimes, approved video streams and draft storage belong to each adapter.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::SystemTime;
use uuid::Uuid;

pub const MAX_IMAGE: usize = 8 * 1024 * 1024;
pub const MAX_LOG: usize = 256 * 1024;
pub const MAX_VIDEO: u64 = 90_000_000;
const MAX_META: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Bug,
    Feature,
}
impl Kind {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Bug => "bug",
            Self::Feature => "fr",
        }
    }
}

/// An application-owned mapping from the pomoi slug to its Forgejo repository.
#[derive(Clone, Copy)]
pub struct Target<'a> {
    pub app: &'a str,
    /// Case-sensitive `owner/repository` on git.oklabs.uk.
    pub repository: &'a str,
}
impl Target<'_> {
    pub fn endpoint(self) -> Result<String> {
        ensure!(
            !self.app.is_empty()
                && self
                    .app
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "Invalid feedback app slug."
        );
        let (owner, repo) = self
            .repository
            .split_once('/')
            .context("Missing feedback repository owner.")?;
        ensure!(
            [owner, repo].into_iter().all(|part| !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))),
            "Invalid feedback repository."
        );
        Ok(format!("https://pomoi.co/api/feedback/{}", self.app))
    }
}

/// A private, per-draft retry key. Never include this in metadata or logs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ReportId(Uuid);

impl ReportId {
    pub fn parse(raw: &str) -> Result<Self> {
        let id = Uuid::parse_str(raw).ok();
        ensure!(
            id.is_some_and(|v| v.get_version_num() == 4
                && v.get_variant() == uuid::Variant::RFC4122
                && v.to_string() == raw),
            "Invalid Feedback draft ID."
        );
        Ok(Self(id.unwrap()))
    }
}
impl std::fmt::Debug for ReportId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReportId([private])")
    }
}

pub struct Report<'a> {
    pub report_id: Option<ReportId>,
    pub target: Target<'a>,
    pub text: &'a str,
    pub title: Option<&'a str>,
    pub kind: Kind,
    pub meta: Value,
    pub screenshot: Option<&'a [u8]>,
    pub log: Option<&'a str>,
    pub install_id: Option<Uuid>,
    pub reporter_name: Option<&'a str>,
}

/// Only trusted, fixed field names are passed to the HTTP encoder.
pub enum Field<'a> {
    Text(&'static str, String),
    Screenshot(&'a [u8]),
    Log(&'a str),
}

impl<'a> Report<'a> {
    /// Validate before staging a send. Preserve field order across HTTP backends.
    pub fn fields(self) -> Result<Vec<Field<'a>>> {
        self.target.endpoint()?;
        ensure!(
            self.text.chars().count() <= 10_000 && !self.text.contains('\0'),
            "Feedback must contain at most 10,000 characters and no NUL characters."
        );
        ensure!(
            self.title.is_none_or(|s| s.chars().count() <= 256),
            "Feedback title must be at most 256 characters."
        );
        ensure!(
            self.meta.is_object(),
            "Feedback metadata must be a JSON object."
        );
        ensure!(
            !self.meta.as_object().is_some_and(|meta| meta
                .keys()
                .any(|key| key.eq_ignore_ascii_case("install_id")
                    || key.eq_ignore_ascii_case("report_id")
                    || key.eq_ignore_ascii_case("reporter_name"))),
            "Feedback identity belongs in private multipart fields."
        );
        let meta = serde_json::to_string(&self.meta)?;
        ensure!(
            meta.len() <= MAX_META,
            "Feedback metadata must be at most 16 KiB."
        );
        ensure!(
            self.screenshot.is_none_or(|b| b.len() <= MAX_IMAGE),
            "Screenshot must be at most 8 MB."
        );
        ensure!(
            self.log.is_none_or(|s| s.len() <= MAX_LOG),
            "Log must be at most 256 KB."
        );
        ensure!(
            self.install_id.is_none_or(
                |id| id.get_version_num() == 4 && id.get_variant() == uuid::Variant::RFC4122
            ),
            "Feedback installation ID must be a UUID v4."
        );
        ensure!(
            self.reporter_name
                .is_none_or(|s| s.chars().count() <= 128 && !s.chars().any(char::is_control)),
            "Name or GitHub must contain at most 128 characters without line breaks."
        );

        let mut fields = vec![
            Field::Text("text", self.text.to_owned()),
            Field::Text("kind", self.kind.wire().to_owned()),
        ];
        if let Some(id) = self.report_id {
            ensure!(
                Some(id.0) != self.install_id,
                "Feedback requires a distinct draft ID."
            );
            fields.push(Field::Text("report_id", id.0.to_string()));
        }
        if let Some(id) = self.install_id {
            fields.push(Field::Text("install_id", id.to_string()));
        }
        fields.push(Field::Text("meta", meta));
        if let Some(name) = self.reporter_name.filter(|name| !name.is_empty()) {
            ensure!(
                self.install_id.is_some(),
                "A reporter name requires a feedback installation ID."
            );
            fields.push(Field::Text("reporter_name", name.to_owned()));
        }
        if let Some(title) = self.title {
            fields.push(Field::Text("title", title.to_owned()));
        }
        if let Some(bytes) = self.screenshot {
            ensure!(
                bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "Screenshot must be PNG."
            );

            fields.push(Field::Screenshot(bytes));
        }
        if let Some(log) = self.log {
            fields.push(Field::Log(log));
        }
        Ok(fields)
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Receipt {
    pub issue_number: u64,
    pub issue_url: String,
    /// Set locally, never taken from the response.
    #[serde(skip)]
    pub delivery_endpoint: Option<String>,
}
impl Receipt {
    /// Validate the response body from HTTP 201 against the app's tracker.
    pub fn parse(body: &[u8], target: Target<'_>) -> Result<Self> {
        let receipt: Self = serde_json::from_slice(body)
            .context("Couldn't confirm the created issue. Your draft is kept.")?;
        target.validate_issue(receipt.issue_number, &receipt.issue_url)?;
        Ok(receipt)
    }
}

impl Target<'_> {
    /// Reject foreign, malformed and out-of-range links even when the response
    /// also carries an optional private progress ticket.
    pub fn validate_issue(self, number: u64, url: &str) -> Result<()> {
        self.endpoint()?;
        ensure!(
            (1..=i64::MAX as u64).contains(&number)
                && url == format!("https://git.oklabs.uk/{}/issues/{number}", self.repository),
            "Unexpected feedback issue link. Your draft is kept."
        );
        Ok(())
    }
}

/// Persist an absolute time for HTTP-date and delta-seconds alike, so a
/// restart does not reset a rate limit's delay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryAfter(pub chrono::DateTime<chrono::Utc>);
impl RetryAfter {
    // A proxy may return a bogus date or an arbitrarily long decimal.
    // Never block a manual retry for more than one hour.
    const MAX_DELAY: chrono::TimeDelta = chrono::TimeDelta::hours(1);
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        let now = chrono::DateTime::<chrono::Utc>::from(SystemTime::now());
        let time = if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
            let seconds = value.parse::<i64>().unwrap_or(i64::MAX);
            now + chrono::TimeDelta::seconds(seconds.min(Self::MAX_DELAY.num_seconds()))
        } else {
            chrono::DateTime::parse_from_rfc2822(value).ok()?.to_utc()
        };
        Some(Self(time.min(now + Self::MAX_DELAY)))
    }
}
impl std::fmt::Display for RetryAfter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.format("%Y-%m-%d %H:%M:%S UTC"))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeliveryState {
    #[default]
    Draft,
    Uncertain,
    RateLimited(Option<RetryAfter>),
}
impl DeliveryState {
    /// Check an explicit retry before preparing attachments. A missing or
    /// expired deadline permits user action, never automatic resubmission.
    pub fn check_retry(self) -> Result<()> {
        if let Self::RateLimited(Some(deadline)) = self {
            // Ignore impossible legacy deadlines. Re-clamping relative to
            // each check would keep moving the deadline on every restart.
            let now = chrono::DateTime::<chrono::Utc>::from(SystemTime::now());
            ensure!(
                deadline.0 <= now || deadline.0 > now + RetryAfter::MAX_DELAY,
                "Feedback is rate limited. Retry after {deadline}."
            );
        }
        Ok(())
    }

    pub fn is_draft(&self) -> bool {
        *self == Self::Draft
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_state_survives_storage_and_does_not_extend_an_expired_delay() {
        let state = DeliveryState::RateLimited(RetryAfter::parse("3600"));
        let saved = serde_json::to_vec(&state).unwrap();
        let restored: DeliveryState = serde_json::from_slice(&saved).unwrap();
        assert_eq!(restored, state);
        assert!(restored.check_retry().is_err());
        let past = RetryAfter::parse("Wed, 21 Oct 2015 07:28:00 GMT").unwrap();
        assert!(DeliveryState::RateLimited(Some(past)).check_retry().is_ok());
        assert!(DeliveryState::Uncertain.check_retry().is_ok());
    }

    #[test]
    fn identifiers_are_separate_from_public_fields() {
        let target = Target {
            app: "ok-player",
            repository: "BeFeast/ok-player",
        };
        let raw = "87a84a24-6a4a-48c8-b5ba-34352eea1ea8";
        let report = || Report {
            target,
            report_id: Some(ReportId::parse(raw).unwrap()),
            text: "Playback stopped",
            title: None,
            kind: Kind::Bug,
            meta: serde_json::json!({"version":"1"}),
            screenshot: None,
            log: None,
            install_id: None,
            reporter_name: None,
        };
        let fields = report().fields().unwrap();
        assert!(matches!(fields.as_slice(), [
            Field::Text("text", _), Field::Text("kind", kind),
            Field::Text("report_id", id), Field::Text("meta", meta)
        ] if kind == "bug" && id == raw && !meta.contains(raw)));
        assert!(Report {
            install_id: Some(raw.parse().unwrap()),
            ..report()
        }
        .fields()
        .is_err());
        assert!(Report {
            meta: serde_json::json!({"Report_ID":raw}),
            ..report()
        }
        .fields()
        .is_err());
        assert!(!format!("{:?}", ReportId::parse(raw).unwrap()).contains(raw));
    }

    #[test]
    fn receipts_are_app_bound_and_ignore_server_supplied_endpoints() {
        for app in ["okilum", "ok-player", "karaoke"] {
            let repo = format!("BeFeast/{app}");
            let target = Target {
                app,
                repository: &repo,
            };
            let url = format!("https://git.oklabs.uk/{repo}/issues/42");
            let body = serde_json::json!({"issue_url":url, "issue_number":42, "delivery_endpoint":"https://example.org"});
            let receipt = Receipt::parse(&serde_json::to_vec(&body).unwrap(), target).unwrap();
            assert!(receipt.delivery_endpoint.is_none());
            assert!(target.validate_issue(43, &url).is_err());
            assert!(target
                .validate_issue(42, &format!("{url}?redirect=elsewhere"))
                .is_err());
        }
    }
}
