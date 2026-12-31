//! An explicit comparison of one local video with one selected Direct Play
//! edition. Each step yields to sign-out, privacy changes and playback. There
//! is no decoder handoff, persisted URL, background discovery or reporting
//! until both complete byte streams match and the edition is revalidated.
use super::{Failure, Server, direct, viewing};
use crate::local_catalog::identity::FileComparison;
use serde_json::{Value, json};
use std::path::Path;
use ureq::http::HeaderValue;
use uuid::Uuid;

const STEP: u64 = 4 * 1024 * 1024;

fn original(
    server: &Server,
    item: Uuid,
    version: &str,
    revision: &str,
) -> Result<(Value, bool), Failure> {
    let reply = server.playback_info(item)?;
    let sources = reply["MediaSources"]
        .as_array()
        .ok_or(Failure::InvalidReply)?;
    let multiple = sources.len() != 1;
    let mut matches = sources.iter().filter(|s| s["Id"] == version);
    let source = matches.next().ok_or(Failure::NoDirectPlay)?;
    if matches.next().is_some()
        || !direct::eligible(source)
        || direct::options::revision(source, multiple) != revision
    {
        return Err(Failure::NoDirectPlay);
    }
    Ok((source.clone(), multiple))
}

pub(super) struct Comparison {
    ticket: String,
    row: Value,
    item: Uuid,
    version: String,
    revision: String,
    length: u64,
    validator: Option<HeaderValue>,
    file: Option<FileComparison>,
    report: bool,
}

impl Comparison {
    pub(super) fn start(
        server: &Server,
        row: &Value,
        id: &str,
        version: &str,
        revision: &str,
        path: &Path,
        report: bool,
    ) -> Result<Self, Failure> {
        let item = Uuid::parse_str(id).map_err(|_| Failure::InvalidRequest)?;
        let (source, multiple) = original(server, item, version, revision)?;
        let length = source["Size"]
            .as_u64()
            .filter(|size| (1..=i64::MAX as u64).contains(size))
            .ok_or(Failure::NoDirectPlay)?;
        let file = FileComparison::start(path, length).map_err(|_| Failure::InvalidRequest)?;
        // UserData does not distinguish multiple editions. A server with no
        // revision tag cannot prove this file is still current at report time.
        let report = report
            && !multiple
            && source["ETag"]
                .as_str()
                .is_some_and(|v| !v.trim().is_empty());
        Ok(Self {
            ticket: Uuid::new_v4().to_string(),
            row: row.clone(),
            item,
            version: version.to_owned(),
            revision: revision.to_owned(),
            length,
            validator: None,
            file,
            report,
        })
    }

    pub(super) fn status(&self) -> Value {
        match &self.file {
            None => json!({"identical":false}),
            Some(file) => json!({"ticket":self.ticket,"checked":file.checked,"total":self.length}),
        }
    }
}

pub(super) fn advance(
    server: &Server,
    active: &mut Option<Comparison>,
    ticket: &str,
    viewing: &mut viewing::Viewing,
) -> Result<Value, Failure> {
    if viewing.private || active.as_ref().is_none_or(|job| job.ticket != ticket) {
        return Err(Failure::InvalidRequest);
    }
    // Any failed read, stale edition or invalid response consumes the job.
    let mut job = active.take().ok_or(Failure::InvalidRequest)?;
    let file = job.file.as_mut().ok_or(Failure::InvalidRequest)?;
    let first = file.checked;
    let end = (first + STEP).min(job.length);
    let response = server.video(
        job.item,
        &job.version,
        first,
        end - 1,
        job.validator.as_ref(),
    )?;
    if direct::content_length(&response, first, end - 1)? != job.length {
        return Err(Failure::InvalidRange);
    }
    if job.length > STEP {
        // A weak/absent validator is unsafe across multiple requests.
        let tag = response
            .headers()
            .get("ETag")
            .filter(|value| {
                let bytes = value.as_bytes();
                bytes.len() > 2 && bytes.starts_with(b"\"") && bytes.ends_with(b"\"")
            })
            .ok_or(Failure::InvalidRange)?;
        if job
            .validator
            .as_ref()
            .is_some_and(|previous| previous != tag)
        {
            return Err(Failure::InvalidRange);
        }
        job.validator = Some(tag.clone());
    }
    let bytes = direct::read_body(response, end - first)?;
    if server.stopped() {
        return Err(Failure::Expired);
    }
    file.push(&bytes).map_err(|_| Failure::InvalidRequest)?;
    if end < job.length {
        let progress = job.status();
        *active = Some(job);
        return Ok(progress);
    }
    let Some(proof) = job
        .file
        .take()
        .ok_or(Failure::InvalidRequest)?
        .finish()
        .map_err(|_| Failure::InvalidRequest)?
    else {
        return Ok(json!({"identical":false}));
    };
    let (source, multiple) = original(server, job.item, &job.version, &job.revision)?;
    let grant = viewing::Original {
        item: job.item,
        row: &job.row,
        source: &source,
        multiple,
        length: job.length,
    };
    let stream = format!("okpverified://{}", Uuid::new_v4().simple());
    let mut reply = json!({"identical":true,"stream":stream, "canReport":job.report});
    viewing.open(server, grant, &mut reply)?;
    if !proof.unchanged() {
        return Err(Failure::InvalidRequest);
    }
    viewing.bind_local(&stream, proof, job.report)?;
    Ok(reply)
}
