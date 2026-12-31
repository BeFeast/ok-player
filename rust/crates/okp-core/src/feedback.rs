//! Anonymous tester feedback using pomoi's app-scoped multipart API.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};
use uuid::Uuid;

const ENDPOINT: &str = "https://pomoi.co/api/feedback/ok-player";
const ISSUE_BASE: &str = "https://git.oklabs.uk/BeFeast/ok-player/issues/";
const MAX_SCREENSHOT: usize = 8 * 1024 * 1024;
const MAX_STATE: u64 = 12 * 1024 * 1024;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

pub const PRIVACY: &str = "Your description, app and OS details, and any screenshot will be public in the OK Player issue tracker. Name, installation ID and diagnostics are private. Current media details are attached only if you choose to include them.";
const UNCERTAIN: &str = "Could not confirm that your report arrived. It is saved on this device. Retry will not create a second issue.";
const CONFLICT: &str = "An earlier version of this report has already arrived. Send your changes as a new report, or discard them.";
const KEY_LOST: &str = "OK Player can no longer tell whether this report arrived. Check the OK Player issue tracker before sending it as a new report.";
const CLEANUP_FAILED: &str = "Your report arrived, but the saved copy could not be removed. Retry will not create a second issue.";
const LOCAL_ERROR: &str = "Could not save or read feedback on this device.";
const BUSY: &str = "Feedback is being sent from another window.";
const STALE: &str = "The saved feedback has changed. Reopen Feedback before trying again.";

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Bug,
    Feature,
}

/// Deliberately limited to build and platform data. Playback details are private.
#[derive(Clone, Deserialize, Serialize)]
pub struct Metadata {
    pub version: String,
    pub build: String,
    pub source: String,
    pub os: String,
    pub os_version: String,
    pub arch: String,
    pub channel: String,
    /// What a test build is made of; absent in a published build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_build: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mpv_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ffmpeg_version: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Diagnostics {
    pub playback: Playback,
    pub fullscreen: bool,
    pub width: u32,
    pub height: u32,
    /// How long the last film took to begin, on a device that plays from its own server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening: Option<Opening>,
}

/// Milliseconds from the choice of a film to each stage of opening it. Numbers and marks only: a
/// shell cannot send a title or an address here.
#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Opening {
    /// The picture came as it is on the server.
    pub copied: bool,
    /// A copy failed first.
    pub retried: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ready: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<ServerTimes>,
}

/// What the server needed for its parts.
#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ServerTimes {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub master: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub init: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment: Option<u64>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct MediaDetails {
    pub title: Option<String>,
    pub local_path: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LogEvent {
    Opening,
    Loaded,
    PlaybackRestarted,
    PlaybackFailed,
    DecoderWarning,
    AudioGraphWarning,
    EngineWarning,
    Stopped,
}

const LOG_TAIL_LIMIT: usize = 128;
static RECENT_LOGS: Mutex<VecDeque<LogEvent>> = Mutex::new(VecDeque::new());

pub fn record_event(event: LogEvent) {
    let Ok(mut logs) = RECENT_LOGS.lock() else {
        return;
    };
    if logs.len() == LOG_TAIL_LIMIT {
        logs.pop_front();
    }
    logs.push_back(event);
}

/// Classify the engine log locally. Even unfamiliar messages produce a fixed
/// event name, so URLs, media names and arbitrary credentials cannot pass through.
pub fn record_engine_warning(message: &str, audio_graph: bool) {
    record_event(if audio_graph {
        LogEvent::AudioGraphWarning
    } else if crate::playback_failure::is_mpv_codec_failure(message) {
        LogEvent::DecoderWarning
    } else {
        LogEvent::EngineWarning
    });
}

fn recent_logs() -> Vec<LogEvent> {
    RECENT_LOGS
        .lock()
        .map(|logs| logs.iter().copied().collect())
        .unwrap_or_default()
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Playback {
    Idle,
    Loading,
    Playing,
    Paused,
    Buffering,
    Ended,
    Error,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Report {
    pub text: String,
    pub kind: Kind,
    pub reporter_name: String,
    pub meta: Metadata,
    pub diagnostics: Option<Diagnostics>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent_logs: Option<Vec<LogEvent>>,
    /// Base64 keeps the PNG portable over the JSON bridge and in the saved draft.
    pub screenshot: Option<String>,
}

impl Report {
    pub fn encode_screenshot(png: &[u8]) -> Result<String, &'static str> {
        validate_png(png)?;
        Ok(STANDARD.encode(png))
    }

    fn private_log(
        &mut self,
        saved: Option<&Report>,
        retrying: bool,
    ) -> Result<Option<Vec<u8>>, &'static str> {
        const ERROR: &str = "Could not prepare feedback diagnostics.";
        // An older submission already has a report ID tied to the original log bytes.
        if retrying
            && self.media.is_none()
            && saved.is_some_and(|report| {
                report.diagnostics.is_some()
                    && report.recent_logs.is_none()
                    && report.media.is_none()
            })
        {
            self.recent_logs = None;
            return self
                .diagnostics
                .as_ref()
                .map(serde_json::to_vec_pretty)
                .transpose()
                .map_err(|_| ERROR);
        }
        if self.diagnostics.is_none() {
            self.recent_logs = None;
        } else {
            self.recent_logs = Some(
                saved
                    .and_then(|report| report.recent_logs.clone())
                    .unwrap_or_else(recent_logs),
            );
        }
        let limit = |value: &mut Option<String>| {
            if let Some(text) = value {
                *text = text
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(2048)
                    .collect();
            }
        };
        if let Some(media) = &mut self.media {
            limit(&mut media.title);
            limit(&mut media.local_path);
            if media
                .local_path
                .as_ref()
                .is_some_and(|path| !Path::new(path).is_absolute())
            {
                media.local_path = None;
            }
        }
        if self.diagnostics.is_none() && self.media.is_none() {
            return Ok(None);
        }
        #[derive(Serialize)]
        struct PrivateLog<'a> {
            schema_version: u8,
            #[serde(flatten)]
            state: Option<&'a Diagnostics>,
            #[serde(skip_serializing_if = "Option::is_none")]
            recent_logs: Option<&'a [LogEvent]>,
            #[serde(skip_serializing_if = "Option::is_none")]
            media: Option<&'a MediaDetails>,
        }
        serde_json::to_vec_pretty(&PrivateLog {
            schema_version: 1,
            state: self.diagnostics.as_ref(),
            recent_logs: self.recent_logs.as_deref(),
            media: self.media.as_ref(),
        })
        .map(Some)
        .map_err(|_| ERROR)
    }

    pub fn screenshot_bytes(&self) -> Result<Option<Vec<u8>>, &'static str> {
        self.screenshot.as_deref().map(decode_png).transpose()
    }
}

fn validate_png(png: &[u8]) -> Result<(), &'static str> {
    if png.len() > MAX_SCREENSHOT {
        Err(
            "The screenshot exceeds 8 MiB. Remove it or resize the player window and capture again.",
        )
    } else if !png.starts_with(PNG_SIGNATURE) {
        Err("The screenshot is not a PNG.")
    } else {
        Ok(())
    }
}

fn decode_png(encoded: &str) -> Result<Vec<u8>, &'static str> {
    if encoded.len() > MAX_SCREENSHOT.div_ceil(3) * 4 {
        return Err("The screenshot exceeds 8 MiB.");
    }
    let png = STANDARD
        .decode(encoded)
        .map_err(|_| "The screenshot is not a PNG.")?;
    validate_png(&png)?;
    Ok(png)
}

#[derive(Deserialize)]
pub struct Submission {
    pub token: Option<Uuid>,
    pub report: Report,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Draft {
    pub token: Uuid,
    pub report: Report,
    pub message: String,
}

#[derive(Default, Deserialize, Serialize)]
struct State {
    install_id: Option<Uuid>,
    reporter_name: String,
    draft: Option<Draft>,
    /// Names the draft to the service, which answers a repeat with the same issue. Made before
    /// the first attempt. A draft without one goes out as a new report. Never shown to a shell.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_report_id"
    )]
    report_id: Option<Uuid>,
}

impl State {
    /// What the send button does next, in the words of all three shells.
    fn send_label(&self) -> &'static str {
        match (&self.draft, self.report_id) {
            (None, _) => "Send",
            (Some(_), Some(_)) => "Retry",
            (Some(_), None) => "Send as New Report",
        }
    }
}

/// A damaged key must not take the viewer's words with it: it reads as the nil UUID.
fn read_report_id<'de, D: serde::Deserializer<'de>>(data: D) -> Result<Option<Uuid>, D::Error> {
    let saved = Option::<serde_json::Value>::deserialize(data)?;
    Ok(saved.map(|value| {
        value
            .as_str()
            .and_then(|text| text.parse::<Uuid>().ok())
            // The service takes only random keys.
            .filter(|id| id.get_version_num() == 4 && id.get_variant() == uuid::Variant::RFC4122)
            .unwrap_or(Uuid::nil())
    }))
}

#[derive(Serialize)]
pub struct Form {
    pub privacy: &'static str,
    pub reporter_name: String,
    pub draft: Option<Draft>,
    pub send_label: &'static str,
}

#[derive(Deserialize, Serialize)]
pub struct Receipt {
    pub issue_number: u64,
    pub issue_url: String,
}

#[derive(Debug)]
pub struct SendFailure {
    pub message: &'static str,
    /// Present only when this attempt saved a pending report.
    pub token: Option<Uuid>,
    /// The new title of the send button, present together with the token.
    pub send_label: Option<&'static str>,
}

impl From<&'static str> for SendFailure {
    fn from(message: &'static str) -> Self {
        Self {
            message,
            token: None,
            send_label: None,
        }
    }
}

pub struct Outbox {
    path: PathBuf,
    endpoint: String,
}

impl Outbox {
    pub fn new(config_dir: &Path) -> Self {
        Self {
            path: config_dir.join("feedback.json"),
            endpoint: ENDPOINT.into(),
        }
    }

    /// Use a separate queue for the loopback verifier. Production reports always use pomoi.
    pub fn loopback(directory: &Path, port: u16) -> Self {
        Self {
            path: directory.join("feedback-test.json"),
            endpoint: format!("http://127.0.0.1:{port}/api/feedback/ok-player"),
        }
    }

    pub fn form(&self) -> Result<Form, &'static str> {
        let state = self.read()?;
        Ok(Form {
            privacy: PRIVACY,
            send_label: state.send_label(),
            reporter_name: state.reporter_name,
            draft: state.draft,
        })
    }

    pub fn discard(&self, token: Uuid) -> Result<(), &'static str> {
        let _lock = self.lock()?;
        let mut state = self.read()?;
        if state.draft.as_ref().map(|draft| draft.token) != Some(token) {
            return Err(STALE);
        }
        state.draft = None;
        state.report_id = None;
        self.save(&state)
    }

    pub fn submit(&self, token: Option<Uuid>, mut report: Report) -> Result<Receipt, SendFailure> {
        let screenshot = report.screenshot_bytes()?;
        if report.text.chars().count() > 10_000 || report.text.contains('\0') {
            return Err(
                "The description must contain at most 10,000 characters and no NUL characters."
                    .into(),
            );
        }
        let name = report.reporter_name.trim();
        if name.chars().count() > 128 || name.chars().any(char::is_control) {
            return Err(
                "The name must contain at most 128 characters and no control characters.".into(),
            );
        }
        let meta =
            serde_json::to_vec(&report.meta).map_err(|_| "Could not prepare system details.")?;
        let _lock = self.lock()?;
        let mut state = self.read()?;
        if state.draft.as_ref().map(|draft| draft.token) != token {
            return Err(STALE.into());
        }
        state.reporter_name = name.to_owned();
        let log = report.private_log(
            state.draft.as_ref().map(|draft| &draft.report),
            state.report_id.is_some(),
        )?;
        let install_id = *state.install_id.get_or_insert_with(Uuid::new_v4);
        if state.draft.is_none() {
            state.report_id = None;
        }
        // Kept for an edited report too: only the service knows whether the earlier text arrived.
        let report_id = *state.report_id.get_or_insert_with(Uuid::new_v4);
        let (boundary, body) = multipart(
            &report,
            &meta,
            screenshot.as_deref(),
            log.as_deref(),
            install_id,
            report_id,
        );
        let token = Uuid::new_v4();
        state.draft = Some(Draft {
            token,
            report,
            message: UNCERTAIN.into(),
        });
        self.save(&state)?;
        match self.post(&boundary, &body) {
            Ok(receipt) => {
                let send_label = state.send_label();
                state.draft = None;
                state.report_id = None;
                self.save(&state).map_err(|_| SendFailure {
                    message: CLEANUP_FAILED,
                    token: Some(token),
                    send_label: Some(send_label),
                })?;
                Ok(receipt)
            }
            Err(message) => {
                if let Some(draft) = &mut state.draft {
                    draft.message = message.into();
                }
                if message == CONFLICT {
                    // The key belongs to the text that arrived. This one needs its own.
                    state.report_id = None;
                }
                // The durable pre-send snapshot already has the same retry token.
                let _ = self.save(&state);
                Err(SendFailure {
                    message,
                    token: Some(token),
                    send_label: Some(state.send_label()),
                })
            }
        }
    }

    fn read(&self) -> Result<State, &'static str> {
        match File::open(&self.path) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(MAX_STATE + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| LOCAL_ERROR)?;
                if bytes.len() as u64 > MAX_STATE {
                    return Err(LOCAL_ERROR);
                }
                let mut state: State = serde_json::from_slice(&bytes).map_err(|_| LOCAL_ERROR)?;
                if state.report_id == Some(Uuid::nil()) {
                    state.report_id = None;
                    if let Some(draft) = &mut state.draft {
                        draft.message = KEY_LOST.into();
                    }
                }
                Ok(state)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(_) => Err(LOCAL_ERROR),
        }
    }

    fn lock(&self) -> Result<OutboxLock, &'static str> {
        let directory = self.path.parent().ok_or(LOCAL_ERROR)?;
        fs::create_dir_all(directory).map_err(|_| LOCAL_ERROR)?;
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("lock"))
            .map_err(|_| LOCAL_ERROR)?;
        file.try_lock().map_err(|_| BUSY)?;
        Ok(OutboxLock(file))
    }

    fn save(&self, state: &State) -> Result<(), &'static str> {
        let mut file = tempfile::NamedTempFile::new_in(self.path.parent().ok_or(LOCAL_ERROR)?)
            .map_err(|_| LOCAL_ERROR)?;
        serde_json::to_writer(&mut file, state).map_err(|_| LOCAL_ERROR)?;
        file.as_file().sync_all().map_err(|_| LOCAL_ERROR)?;
        file.persist(&self.path).map_err(|_| LOCAL_ERROR)?;
        Ok(())
    }

    fn post(&self, boundary: &str, body: &[u8]) -> Result<Receipt, &'static str> {
        let mut config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(45)))
            .max_redirects(0)
            .http_status_as_error(false);
        if self.endpoint.starts_with("http://127.0.0.1:") {
            config = config.proxy(None);
        }
        let response = ureq::Agent::new_with_config(config.build())
            .post(&self.endpoint)
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .send(body)
            .map_err(|_| UNCERTAIN)?;
        match response.status().as_u16() {
            201 => {
                let mut bytes = Vec::new();
                response
                    .into_body()
                    .into_reader()
                    .take(4097)
                    .read_to_end(&mut bytes)
                    .map_err(|_| UNCERTAIN)?;
                let receipt: Receipt = serde_json::from_slice(&bytes).map_err(|_| UNCERTAIN)?;
                if bytes.len() > 4096
                    || receipt.issue_number == 0
                    || receipt.issue_url != format!("{ISSUE_BASE}{}", receipt.issue_number)
                {
                    return Err(UNCERTAIN);
                }
                Ok(receipt)
            }
            400 | 413 | 415 => Err(
                "The service rejected this report. Check the description and attachments before retrying.",
            ),
            404 => {
                Err("OK Player feedback is not available on the server yet. Your report was saved.")
            }
            409 => Err(CONFLICT),
            429 => {
                Err("The feedback service is rate limited. Your report was saved. Try again later.")
            }
            503 => Err("The feedback service is temporarily unavailable. Your report was saved."),
            _ => Err(UNCERTAIN),
        }
    }
}

struct OutboxLock(File);

impl Drop for OutboxLock {
    fn drop(&mut self) {
        // A subprocess between fork and exec can briefly share the file
        // description. Unlock now instead of waiting for its final close.
        let _ = self.0.unlock();
    }
}

fn multipart(
    report: &Report,
    meta: &[u8],
    png: Option<&[u8]>,
    log: Option<&[u8]>,
    install_id: Uuid,
    report_id: Uuid,
) -> (String, Vec<u8>) {
    let boundary = format!("okp-{}", Uuid::new_v4());
    let mut bytes = Vec::new();
    let mut part = |name: &str, file: Option<(&str, &str)>, data: &[u8]| {
        write!(
            bytes,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\""
        )
        .expect("Vec write");
        if let Some((filename, mime)) = file {
            write!(bytes, "; filename=\"{filename}\"\r\nContent-Type: {mime}").expect("Vec write");
        }
        bytes.extend_from_slice(b"\r\n\r\n");
        bytes.extend_from_slice(data);
        bytes.extend_from_slice(b"\r\n");
    };
    part("text", None, report.text.as_bytes());
    part(
        "kind",
        None,
        match report.kind {
            Kind::Bug => b"bug",
            Kind::Feature => b"fr",
        },
    );
    part("meta", None, meta);
    part("install_id", None, install_id.to_string().as_bytes());
    part("report_id", None, report_id.to_string().as_bytes());
    if !report.reporter_name.trim().is_empty() {
        part(
            "reporter_name",
            None,
            report.reporter_name.trim().as_bytes(),
        );
    }
    if let Some(png) = png {
        part("screenshot", Some(("screenshot.png", "image/png")), png);
    }
    if let Some(log) = log {
        part("log", Some(("log.txt", "text/plain")), log);
    }
    write!(bytes, "--{boundary}--\r\n").expect("Vec write");
    (boundary, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::mpsc,
        thread,
    };

    fn report() -> Report {
        Report {
            text: "A synthetic playback report".into(),
            kind: Kind::Feature,
            reporter_name: "Example Reporter".into(),
            meta: Metadata {
                version: "0.11.0".into(),
                build: "702".into(),
                source: "0123456789abcdef0123456789abcdef01234567".into(),
                os: "linux".into(),
                os_version: "Debian 13".into(),
                arch: "x86_64".into(),
                channel: "preview".into(),
                test_build: None,
                install_kind: Some("AppImage".into()),
                update_channel: Some("candidate".into()),
                mpv_version: Some("0.41.0".into()),
                ffmpeg_version: Some("7.1".into()),
            },
            diagnostics: Some(Diagnostics {
                playback: Playback::Paused,
                fullscreen: false,
                width: 960,
                height: 580,
                opening: None,
            }),
            media: None,
            recent_logs: None,
            screenshot: Some("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jZ0sAAAAASUVORK5CYII=".into()),
        }
    }

    #[test]
    fn a_test_build_in_the_shells_report_reaches_the_sent_metadata() {
        let sent = |meta: &str| {
            let meta: Metadata = serde_json::from_str(meta).unwrap();
            serde_json::to_value(meta).unwrap()
        };
        let published = r#"{"version":"0.11.0","build":"42.7","source":"example","os":"macOS",
            "os_version":"14","arch":"aarch64","channel":"beta"}"#;
        assert!(sent(published).get("test_build").is_none());
        let marked = published.replace('}', r##","test_build":"main 42 (01234567) + #7"}"##);
        assert_eq!(sent(&marked)["test_build"], "main 42 (01234567) + #7");
    }

    #[test]
    fn mobile_metadata_round_trips_without_desktop_fields() {
        let original = serde_json::json!({
            "version": "0.11.0", "build": "42.7", "source": "example", "os": "iOS",
            "os_version": "26.0", "arch": "aarch64", "channel": "testflight"
        });
        let decoded: Metadata = serde_json::from_value(original.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), original);
    }

    #[test]
    fn the_times_of_a_film_are_sent_as_numbers_and_nothing_that_names_it() {
        let (port, requests, worker) = fixture(vec![CREATED]);
        let dir = tempfile::tempdir().unwrap();
        let mut report = report();
        let shell = r#"{"playback":"idle","fullscreen":false,"width":402,"height":874,"opening":{
            "copied":true,"retried":false,"url":120,"ready":900,"picture":1450,"title":"Low Tide",
            "server":{"master":40,"segment":700,"address":"https://jellyfin.example"}}}"#;
        report.diagnostics = Some(serde_json::from_str(shell).unwrap());
        Outbox::loopback(dir.path(), port)
            .submit(None, report)
            .unwrap();
        let (headers, body) = requests.recv().unwrap();
        let log: serde_json::Value =
            serde_json::from_slice(&field(&headers, &body, "log")).unwrap();
        let times = serde_json::json!({"copied":true,"retried":false,"url":120,"ready":900,
            "picture":1450,"server":{"master":40,"segment":700}});
        assert_eq!(log["opening"], times);
        let sent = String::from_utf8_lossy(&body);
        assert!(!sent.contains("Low Tide") && !sent.contains("jellyfin.example"));
        // A shell without such times, and a report kept by an older version, stay as they were.
        let before = r#"{"playback":"idle","fullscreen":false,"width":1,"height":1}"#;
        let before: Diagnostics = serde_json::from_str(before).unwrap();
        assert!(
            serde_json::to_value(before)
                .unwrap()
                .get("opening")
                .is_none()
        );
        worker.join().unwrap();
    }

    type Request = (String, Vec<u8>);

    const CREATED: (&str, &str) = (
        "201 Created",
        r#"{"issue_number":17,"issue_url":"https://git.oklabs.uk/BeFeast/ok-player/issues/17"}"#,
    );
    /// The report arrives and the connection closes without an answer.
    const LOST: (&str, &str) = ("", "");

    fn fixture(
        responses: Vec<(&'static str, &'static str)>,
    ) -> (u16, mpsc::Receiver<Request>, thread::JoinHandle<()>) {
        fixture_with(responses, || {})
    }

    fn fixture_with(
        responses: Vec<(&'static str, &'static str)>,
        before_answer: impl Fn() + Send + 'static,
    ) -> (u16, mpsc::Receiver<Request>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, receiver) = mpsc::channel();
        let worker = thread::spawn(move || {
            for (status, payload) in responses {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut input = BufReader::new(&mut socket);
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    assert!(input.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    headers.push_str(&line);
                }
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap();
                let mut bytes = vec![0; length];
                input.read_exact(&mut bytes).unwrap();
                before_answer();
                sender.send((headers, bytes)).unwrap();
                if (status, payload) == LOST {
                    continue;
                }
                write!(
                    socket,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                )
                .unwrap();
            }
        });
        (port, receiver, worker)
    }

    fn field(headers: &str, body: &[u8], name: &str) -> Vec<u8> {
        let boundary = headers
            .lines()
            .find_map(|line| line.split_once("boundary=").map(|(_, value)| value))
            .unwrap();
        let line = format!("--{boundary}");
        let field = format!("name=\"{name}\"");
        // Find the header in the raw body so the screenshot's binary bytes stay intact.
        let start = body
            .windows(field.len())
            .position(|part| part == field.as_bytes())
            .unwrap();
        let offset = body[start..]
            .windows(4)
            .position(|part| part == b"\r\n\r\n")
            .unwrap()
            + start
            + 4;
        let end = body[offset..]
            .windows(line.len())
            .position(|part| part == line.as_bytes())
            .unwrap()
            + offset;
        body[offset..end - 2].to_vec()
    }

    /// The issue tracker of the macOS check takes exactly these, so a new field shows
    /// here first and not after an hour of that check.
    #[test]
    fn a_report_has_the_fields_of_the_shared_list() {
        #[derive(Deserialize)]
        struct Fields {
            always: Vec<String>,
            when_given: Vec<String>,
        }
        let file =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/feedback_fields.json");
        let json = fs::read_to_string(file).expect("the shared list");
        let Fields { always, when_given } = serde_json::from_str(&json).expect("a readable list");
        let sent = |report: &Report, extra: Option<&[u8]>| -> Vec<String> {
            let (_, body) = multipart(report, b"{}", extra, extra, Uuid::nil(), Uuid::nil());
            let body = String::from_utf8(body).unwrap();
            let names = body.split("form-data; name=\"").skip(1);
            names
                .map(|part| part.split('"').next().unwrap().to_owned())
                .collect()
        };
        let mut report = report();
        assert_eq!(
            sent(&report, Some(b"x")),
            [&always[..], &when_given].concat()
        );
        report.reporter_name.clear();
        assert_eq!(sent(&report, None), always);
    }

    #[test]
    fn retries_only_on_request_and_keeps_private_data_out_of_metadata() {
        let (port, requests, worker) = fixture(vec![
            ("503 Service Unavailable", "{}"),
            (
                "201 Created",
                r#"{"issue_number":17,"issue_url":"https://git.oklabs.uk/BeFeast/ok-player/issues/17"}"#,
            ),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), port);
        let report = report();
        let error = outbox.submit(None, report.clone()).err().unwrap();
        let (headers, body) = requests.recv().unwrap();
        assert!(headers.starts_with("POST /api/feedback/ok-player HTTP/1.1\r\n"));
        assert!(!headers.to_ascii_lowercase().contains("authorization:"));
        assert_eq!(field(&headers, &body, "kind"), b"fr");
        assert_eq!(field(&headers, &body, "text"), report.text.as_bytes());
        assert_eq!(
            field(&headers, &body, "reporter_name"),
            report.reporter_name.as_bytes()
        );
        let id = field(&headers, &body, "install_id");
        let meta: serde_json::Value =
            serde_json::from_slice(&field(&headers, &body, "meta")).unwrap();
        assert_eq!(meta["os"], "linux");
        assert_eq!(meta["install_kind"], "AppImage");
        assert_eq!(meta["mpv_version"], "0.41.0");
        assert_eq!(meta["ffmpeg_version"], "7.1");
        assert_eq!(meta["update_channel"], "candidate");
        assert_eq!(meta.as_object().unwrap().len(), 11);
        let log: serde_json::Value =
            serde_json::from_slice(&field(&headers, &body, "log")).unwrap();
        assert_eq!(log["playback"], "paused");
        assert_eq!(log["schema_version"], 1);
        assert_eq!(
            field(&headers, &body, "screenshot"),
            report.screenshot_bytes().unwrap().unwrap()
        );

        let reopened = Outbox::loopback(dir.path(), port);
        let draft = reopened.form().unwrap().draft.unwrap();
        assert_eq!(draft.message, error.message);
        assert_eq!(Some(draft.token), error.token);
        assert_eq!(draft.report.text, report.text);
        assert_eq!(
            reopened
                .submit(None, report)
                .err()
                .map(|error| error.message),
            Some(STALE)
        );
        assert!(requests.try_recv().is_err());
        let receipt = reopened.submit(Some(draft.token), draft.report).unwrap();
        assert_eq!(receipt.issue_number, 17);
        assert!(reopened.form().unwrap().draft.is_none());
        assert_eq!(reopened.form().unwrap().reporter_name, "Example Reporter");
        let (headers, body) = requests.recv().unwrap();
        assert_eq!(field(&headers, &body, "install_id"), id);
        worker.join().unwrap();
    }

    /// The request without its random multipart boundary.
    fn content((headers, body): &Request) -> Vec<u8> {
        let boundary = headers.split_once("boundary=").unwrap().1;
        let boundary = boundary.lines().next().unwrap();
        String::from_utf8_lossy(body).replace(boundary, "").into()
    }

    fn report_id((headers, body): &Request) -> String {
        String::from_utf8(field(headers, body, "report_id")).unwrap()
    }

    fn saved(outbox: &Outbox) -> serde_json::Value {
        serde_json::from_slice(&fs::read(&outbox.path).unwrap()).unwrap()
    }

    #[test]
    fn a_lost_answer_is_retried_after_a_restart_as_the_same_report() {
        let (port, requests, worker) = fixture(vec![LOST, CREATED, CREATED]);
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), port);
        assert_eq!(outbox.form().unwrap().send_label, "Send");
        let failure = outbox.submit(None, report()).err().unwrap();
        assert_eq!(failure.message, UNCERTAIN);
        assert_eq!(failure.send_label, Some("Retry"));
        let first = requests.recv().unwrap();
        let key = report_id(&first);
        assert_eq!(key.parse::<Uuid>().unwrap().get_version_num(), 4);
        assert_eq!(saved(&outbox)["report_id"], key.as_str());

        // Only its own private field carries the key.
        assert_eq!(
            String::from_utf8_lossy(&first.1)
                .matches(key.as_str())
                .count(),
            1
        );
        let reopened = Outbox::loopback(dir.path(), port);
        let form = reopened.form().unwrap();
        assert!(!serde_json::to_string(&form).unwrap().contains(&key));
        assert!(!format!("{failure:?}").contains(&key));
        assert_eq!(form.send_label, "Retry");

        record_event(LogEvent::PlaybackRestarted);
        let draft = form.draft.unwrap();
        reopened.submit(Some(draft.token), draft.report).unwrap();
        let second = requests.recv().unwrap();
        assert!(
            content(&first) == content(&second),
            "the service compares every field"
        );
        assert!(saved(&reopened).get("report_id").is_none());

        reopened.submit(None, report()).unwrap();
        assert_ne!(report_id(&requests.recv().unwrap()), key);
        worker.join().unwrap();
    }

    #[test]
    fn retrying_a_draft_from_before_the_log_tail_keeps_the_original_payload() {
        let (port, requests, worker) = fixture(vec![CREATED]);
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), port);
        let mut report = report();
        report.meta.install_kind = None;
        report.meta.update_channel = None;
        report.meta.mpv_version = None;
        report.meta.ffmpeg_version = None;
        let original_log = serde_json::to_vec_pretty(report.diagnostics.as_ref().unwrap()).unwrap();
        let key = Uuid::new_v4();
        let token = Uuid::new_v4();
        outbox
            .save(&State {
                install_id: Some(Uuid::new_v4()),
                reporter_name: report.reporter_name.clone(),
                draft: Some(Draft {
                    token,
                    report: report.clone(),
                    message: UNCERTAIN.into(),
                }),
                report_id: Some(key),
            })
            .unwrap();

        outbox.submit(Some(token), report).unwrap();
        let request = requests.recv().unwrap();
        assert_eq!(report_id(&request), key.to_string());
        assert_eq!(field(&request.0, &request.1, "log"), original_log);
        worker.join().unwrap();
    }

    #[test]
    fn a_changed_report_becomes_a_second_issue_only_when_the_viewer_says_so() {
        let conflict = (
            "409 Conflict",
            r#"{"error":"report id already used with different content"}"#,
        );
        let (port, requests, worker) = fixture(vec![LOST, conflict, LOST, CREATED]);
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), port);
        let lost = outbox.submit(None, report()).err().unwrap();
        let first = report_id(&requests.recv().unwrap());

        let mut changed = report();
        changed.text.push_str(", with more detail");
        let refused = outbox.submit(lost.token, changed.clone()).err().unwrap();
        assert_eq!(report_id(&requests.recv().unwrap()), first);
        assert_eq!(refused.message, CONFLICT);
        assert_eq!(refused.send_label, Some("Send as New Report"));
        let form = Outbox::loopback(dir.path(), port).form().unwrap();
        assert_eq!(form.send_label, "Send as New Report");
        let draft = form.draft.unwrap();
        assert_eq!(draft.message, CONFLICT);
        assert_eq!(draft.report.text, changed.text);

        // The new report is protected in its turn.
        let lost = outbox.submit(refused.token, changed.clone()).err().unwrap();
        assert_eq!(lost.send_label, Some("Retry"));
        let request = requests.recv().unwrap();
        let second = report_id(&request);
        assert_ne!(second, first);
        assert_eq!(
            field(&request.0, &request.1, "text"),
            changed.text.as_bytes()
        );
        outbox.submit(lost.token, changed).unwrap();
        assert_eq!(report_id(&requests.recv().unwrap()), second);
        worker.join().unwrap();
    }

    #[test]
    fn a_damaged_key_keeps_the_report_and_asks_before_sending_it_as_new() {
        let dir = tempfile::tempdir().unwrap();
        let (port, requests, worker) = fixture(vec![LOST, CREATED]);
        let outbox = Outbox::loopback(dir.path(), port);
        outbox.submit(None, report()).err().unwrap();
        let first = report_id(&requests.recv().unwrap());
        let mut state = saved(&outbox);
        for damaged in [
            serde_json::json!("not a key"),
            serde_json::json!(7),
            serde_json::json!("00000000-0000-0000-0000-000000000000"),
            serde_json::json!("6ba7b810-9dad-11d1-80b4-00c04fd430c8"),
        ] {
            state["report_id"] = damaged;
            fs::write(&outbox.path, state.to_string()).unwrap();
            let form = outbox.form().unwrap();
            assert_eq!(form.send_label, "Send as New Report");
            let draft = form.draft.unwrap();
            assert_eq!(draft.message, KEY_LOST);
            assert_eq!(draft.report.text, report().text);
        }
        let draft = outbox.form().unwrap().draft.unwrap();
        outbox.submit(Some(draft.token), draft.report).unwrap();
        let fresh = report_id(&requests.recv().unwrap());
        assert_eq!(fresh.parse::<Uuid>().unwrap().get_version_num(), 4);
        assert_ne!(fresh, first);
        worker.join().unwrap();
    }

    #[test]
    fn a_draft_from_an_older_version_gets_a_key_with_its_next_attempt() {
        let (port, requests, worker) = fixture(vec![LOST, LOST, CREATED]);
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), port);
        outbox.submit(None, report()).err().unwrap();
        requests.recv().unwrap();
        let mut state = saved(&outbox);
        state.as_object_mut().unwrap().remove("report_id");
        state["draft"]["message"] = "Check the tracker first.".into();
        fs::write(&outbox.path, state.to_string()).unwrap();

        let form = outbox.form().unwrap();
        assert_eq!(form.send_label, "Send as New Report");
        let draft = form.draft.unwrap();
        assert_eq!(draft.message, "Check the tracker first.");
        let lost = outbox.submit(Some(draft.token), report()).err().unwrap();
        let key = report_id(&requests.recv().unwrap());
        outbox.submit(lost.token, report()).unwrap();
        assert_eq!(report_id(&requests.recv().unwrap()), key);
        worker.join().unwrap();
    }

    #[test]
    fn a_saved_copy_that_outlives_its_delivery_is_retried_as_the_same_report() {
        let dir = tempfile::tempdir().unwrap();
        let (file, copy) = (
            dir.path().join("feedback-test.json"),
            dir.path().join("copy"),
        );
        let (port, requests, worker) = fixture_with(vec![CREATED, CREATED], {
            let (file, copy) = (file.clone(), copy.clone());
            move || {
                // A directory in the way makes the save after the answer fail.
                fs::rename(&file, &copy).unwrap();
                fs::create_dir(&file).unwrap();
            }
        });
        let outbox = Outbox::loopback(dir.path(), port);
        let failure = outbox.submit(None, report()).err().unwrap();
        assert_eq!(failure.message, CLEANUP_FAILED);
        assert_eq!(failure.send_label, Some("Retry"));
        let key = report_id(&requests.recv().unwrap());
        fs::remove_dir(&file).unwrap();
        fs::rename(&copy, &file).unwrap();
        let again = outbox.submit(failure.token, report()).err().unwrap();
        assert_eq!(again.message, CLEANUP_FAILED, "it was sent again");
        assert_eq!(report_id(&requests.recv().unwrap()), key);
        worker.join().unwrap();
    }

    #[test]
    fn log_tail_drops_engine_text_and_keeps_opted_in_media_private() {
        record_engine_warning(
            "Failed opening /home/synthetic/Private Show.mkv with Bearer test-secret",
            true,
        );
        let mut report = report();
        let private = String::from_utf8(report.private_log(None, false).unwrap().unwrap()).unwrap();
        assert!(private.contains("audio_graph_warning"));
        assert!(!private.contains("Private Show"));
        assert!(!private.contains("test-secret"));
        report.media = Some(MediaDetails {
            title: Some("Private Show".into()),
            local_path: Some("/home/synthetic/Private Show.mkv".into()),
        });
        report.diagnostics = None;
        let private = report.private_log(None, false).unwrap().unwrap();
        let public = serde_json::to_vec(&report.meta).unwrap();
        let (_, body) = multipart(
            &report,
            &public,
            None,
            Some(&private),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        assert!(String::from_utf8_lossy(&private).contains("Private Show.mkv"));
        assert!(!String::from_utf8_lossy(&private).contains("recent_logs"));
        assert!(!String::from_utf8_lossy(&public).contains("Private Show"));
        assert!(String::from_utf8_lossy(&body).contains("Private Show"));
        report.media = None;
        assert!(report.private_log(None, false).unwrap().is_none());
    }

    #[test]
    fn rate_limit_and_wrong_receipt_keep_the_draft() {
        let (port, requests, worker) = fixture(vec![
            ("429 Too Many Requests", "{}"),
            (
                "201 Created",
                r#"{"issue_number":7,"issue_url":"https://example.org/issues/7"}"#,
            ),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), port);
        let first = outbox.submit(None, report()).err().unwrap();
        assert!(first.message.contains("rate limited"));
        let draft = outbox.form().unwrap().draft.unwrap();
        assert_eq!(first.token, Some(draft.token));
        let next = outbox
            .submit(Some(draft.token), draft.report)
            .err()
            .unwrap();
        assert_eq!(next.message, UNCERTAIN);
        assert_eq!(
            next.token,
            outbox.form().unwrap().draft.map(|draft| draft.token)
        );
        assert_eq!(requests.iter().count(), 2);
        worker.join().unwrap();
    }

    #[test]
    fn keeps_offline_report_until_discard_and_rejects_oversized_input() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), port);
        let mut report = report();
        report.text = "a".repeat(10_001);
        assert!(outbox.submit(None, report.clone()).is_err());
        assert!(outbox.form().unwrap().draft.is_none());
        report.text = String::new();
        assert_eq!(
            outbox.submit(None, report).err().map(|error| error.message),
            Some(UNCERTAIN)
        );
        let draft = outbox.form().unwrap().draft.unwrap();
        assert_eq!(draft.message, UNCERTAIN);
        assert!(saved(&outbox)["report_id"].is_string());
        outbox.discard(draft.token).unwrap();
        assert!(outbox.form().unwrap().draft.is_none());
        assert!(saved(&outbox).get("report_id").is_none());
    }
}
