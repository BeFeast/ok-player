//! Anonymous tester feedback using pomoi's app-scoped multipart API.
pub mod gallery;
mod history;
mod video;
use base64::{Engine, engine::general_purpose::STANDARD};
use history::{Grant, WireReceipt};
pub use history::{Progress, Stage};
pub use oklabs_feedback_wire::Kind;
use oklabs_feedback_wire::{DeliveryState, Field, ReportId, RetryAfter, Target};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;
pub use video::Video;

const TARGET: Target<'static> = Target {
    app: "ok-player",
    repository: "BeFeast/ok-player",
};
#[cfg(test)]
const ISSUE_BASE: &str = "https://git.oklabs.uk/BeFeast/ok-player/issues/";
const MAX_SCREENSHOT: usize = oklabs_feedback_wire::MAX_IMAGE;
// Four original PNGs plus the exact upload, base64-encoded, and room for receipts.
const MAX_STATE: u64 = 56 * 1024 * 1024;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

pub const PRIVACY: &str = "Your description, app and OS details are public in the issue tracker. All screenshots appear in one public PNG. Name, installation ID, diagnostics and video stay private. Video may contain audio and metadata. Attaching it does not authorize analysis. While active, the app checks saved receipts for fixes. Forget a receipt to stop its checks.";
const UNCERTAIN: &str =
    "Delivery could not be confirmed. Check the OK Player issue tracker before retrying.";
const LOCAL_ERROR: &str = "Could not save or read feedback on this device.";
const BUSY: &str = "Feedback is being sent from another window.";
const STALE: &str = "The saved feedback has changed. Reopen Feedback before trying again.";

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
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Diagnostics {
    pub playback: Playback,
    pub fullscreen: bool,
    pub width: u32,
    pub height: u32,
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
    /// Base64 keeps the PNG portable over the JSON bridge and in the saved draft.
    pub screenshot: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_screenshots: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<Video>,
}

impl Report {
    pub fn encode_screenshot(png: &[u8]) -> Result<String, &'static str> {
        validate_png(png)?;
        Ok(STANDARD.encode(png))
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
    #[serde(default, skip_serializing_if = "DeliveryState::is_draft")]
    delivery: DeliveryState,
    // Private to the local outbox. The UI token rotates on each attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    report_id: Option<Uuid>,
    // The PNG encoder can change between an offline attempt and the next app version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    upload_png: Option<gallery::Upload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    video_id: Option<Uuid>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "history::read_grants"
    )]
    history: Vec<Grant>,
    install_id: Option<Uuid>,
    reporter_name: String,
    draft: Option<Draft>,
}

#[derive(Serialize)]
pub struct Form {
    pub history: Vec<Progress>,
    pub privacy: &'static str,
    pub reporter_name: String,
    pub draft: Option<Draft>,
}

#[derive(Deserialize, Serialize)]
pub struct Receipt {
    pub issue_number: u64,
    pub issue_url: String,
    // Generated locally. Never forward a server-controlled message to a shell.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub history_warning: Option<&'static str>,
}

#[derive(Debug)]
pub struct SendFailure {
    pub message: &'static str,
    /// Present only when this attempt saved a pending report.
    pub token: Option<Uuid>,
}

impl From<&'static str> for SendFailure {
    fn from(message: &'static str) -> Self {
        Self {
            message,
            token: None,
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
            endpoint: TARGET.endpoint().expect("valid built-in feedback target"),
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
            history: state
                .history
                .into_iter()
                .map(|grant| grant.progress)
                .collect(),
            privacy: PRIVACY,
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
        state.delivery = DeliveryState::Draft;
        state.report_id = None;
        state.upload_png = None;
        state.draft = None;
        let video_id = state.video_id.take();
        self.save(&state)?;
        self.remove_video(video_id);
        Ok(())
    }

    pub fn submit(&self, token: Option<Uuid>, report: Report) -> Result<Receipt, SendFailure> {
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
        let log = report
            .diagnostics
            .as_ref()
            .and_then(|data| serde_json::to_string_pretty(data).ok());
        let _lock = self.lock()?;
        let mut state = self.read()?;
        if state.draft.as_ref().map(|draft| draft.token) != token {
            return Err(STALE.into());
        }
        if state.draft.is_some() && state.delivery.check_retry().is_err() {
            return Err(SendFailure {
                message: "The feedback service is rate limited. Your report is saved. Try again later.",
                token,
            });
        }
        let install_id = *state.install_id.get_or_insert_with(Uuid::new_v4);
        state.reporter_name = name.to_owned();
        // Legacy drafts have no key. Assign one before any network side effect.
        // Never rotate after an ambiguous response. A changed payload must
        // conflict rather than creating another issue without confirmation.
        if state.draft.is_none() {
            state.report_id = None;
        }
        let report_id = *state.report_id.get_or_insert_with(Uuid::new_v4);
        let Some(key) = ReportId::parse(&report_id.to_string())
            .ok()
            .filter(|_| report_id != install_id)
        else {
            return Err(SendFailure {
                message: "The saved retry key is invalid. Copy the report and check the issue tracker before using Discard draft to start over.",
                token,
            });
        };
        let same_gallery = state.draft.as_ref().is_some_and(|d| {
            d.report.screenshot == report.screenshot
                && d.report.extra_screenshots == report.extra_screenshots
        });
        let screenshot = match state.upload_png.as_ref() {
            Some(saved) if same_gallery && !report.extra_screenshots.is_empty() => {
                Some(saved.restore(&report)?)
            }
            _ => report.screenshot_bytes()?,
        };
        state.upload_png = if report.extra_screenshots.is_empty() {
            None
        } else {
            screenshot
                .as_ref()
                .map(|png| gallery::Upload::new(&report, png))
        };
        let fields = oklabs_feedback_wire::Report {
            target: TARGET,
            report_id: Some(key),
            install_id: Some(install_id),
            reporter_name: Some(name),
            text: &report.text,
            title: None,
            kind: report.kind,
            meta: serde_json::to_value(&report.meta)
                .map_err(|_| "Could not prepare system details.")?,
            screenshot: screenshot.as_deref(),
            log: log.as_deref(),
        }
        .fields()
        .map_err(|_| "Check the feedback details and attachment limits before sending.")?;
        let (boundary, body) = multipart(fields, report.video.as_ref());
        self.recover_videos(&state)?;
        let previous = state.video_id;
        let video = self.stage_video(&state, &report)?;
        state.video_id = video.as_ref().map(|(id, _)| *id);
        let token = Uuid::new_v4();
        state.delivery = DeliveryState::Uncertain;
        state.draft = Some(Draft {
            token,
            report,
            message: UNCERTAIN.into(),
        });
        if let Err(e) = self.save(&state) {
            drop(video);
            self.remove_video(state.video_id);
            return Err(e.into());
        }
        self.remove_video(previous);
        match self.post(
            &boundary,
            &body,
            video.map(|(_, file)| file),
            &mut state.delivery,
        ) {
            Ok(response) => {
                let receipt = state.remember(response, report_id);
                state.delivery = DeliveryState::Draft;
                state.report_id = None;
                state.upload_png = None;
                state.draft = None;
                let video_id = state.video_id.take();
                self.save(&state).map_err(|_| "The issue was created. Local cleanup failed. Check the issue tracker before retrying.")?;
                self.remove_video(video_id);
                Ok(receipt)
            }
            Err(message) => {
                if let Some(draft) = &mut state.draft {
                    draft.message = message.into();
                }
                // The durable pre-send snapshot already has the same retry token.
                let _ = self.save(&state);
                Err(SendFailure {
                    message,
                    token: Some(token),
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
                if let Some(video) = state.draft.as_mut().and_then(|d| d.report.video.as_mut()) {
                    video.source = None;
                }
                state.prune_history();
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
        if file.as_file().metadata().map_err(|_| LOCAL_ERROR)?.len() > MAX_STATE {
            return Err(LOCAL_ERROR);
        }
        file.as_file().sync_all().map_err(|_| LOCAL_ERROR)?;
        file.persist(&self.path).map_err(|_| LOCAL_ERROR)?;
        Ok(())
    }

    fn agent(&self, timeout: Duration) -> ureq::Agent {
        let mut config = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .max_redirects(0)
            .http_status_as_error(false);
        if self.endpoint.starts_with("http://127.0.0.1:") {
            config = config.proxy(None);
        }
        ureq::Agent::new_with_config(config.build())
    }

    fn post(
        &self,
        boundary: &str,
        body: &[u8],
        video: Option<File>,
        delivery: &mut DeliveryState,
    ) -> Result<WireReceipt, &'static str> {
        let request = self
            .agent(Duration::from_secs(if video.is_some() { 240 } else { 45 }))
            .post(&self.endpoint)
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            );
        let response = if let Some(file) = video {
            let end = format!("\r\n--{boundary}--\r\n");
            let len =
                (body.len() + end.len()) as u64 + file.metadata().map_err(|_| LOCAL_ERROR)?.len();
            let mut reader = body.chain(file).chain(end.as_bytes());
            request
                .header("Content-Length", len.to_string())
                .send(ureq::SendBody::from_reader(&mut reader))
        } else {
            request.send(body)
        }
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
                let wire: WireReceipt = serde_json::from_slice(&bytes).map_err(|_| UNCERTAIN)?;
                let receipt = &wire.receipt;
                if bytes.len() > 4096
                    || TARGET
                        .validate_issue(receipt.issue_number, &receipt.issue_url)
                        .is_err()
                {
                    return Err(UNCERTAIN);
                }
                Ok(wire)
            }
            400 | 413 | 415 => Err(
                "The service rejected this report. Check the description and attachments before retrying.",
            ),
            404 => {
                Err("OK Player feedback is not available on the server yet. Your report was saved.")
            }
            409 => Err(
                "An earlier version of this draft was received. Check the issue tracker before discarding or starting a new report.",
            ),
            429 => {
                *delivery = DeliveryState::RateLimited(
                    response
                        .headers()
                        .get("Retry-After")
                        .and_then(|header| header.to_str().ok())
                        .and_then(RetryAfter::parse),
                );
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

fn multipart(fields: Vec<Field<'_>>, video: Option<&Video>) -> (String, Vec<u8>) {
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
    for field in fields {
        match field {
            Field::Text(name, text) => part(name, None, text.as_bytes()),
            Field::Screenshot(bytes) => {
                part("screenshot", Some(("screenshot.png", "image/png")), bytes)
            }
            Field::Log(log) => part("log", Some(("log.txt", "text/plain")), log.as_bytes()),
        }
    }
    if let Some(video) = video {
        let (name, mime) = video.part();
        write!(bytes, "--{boundary}\r\nContent-Disposition: form-data; name=\"video\"; filename=\"{name}\"\r\nContent-Type: {mime}\r\n\r\n").expect("Vec write");
    } else {
        write!(bytes, "--{boundary}--\r\n").expect("Vec write");
    }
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
            },
            diagnostics: Some(Diagnostics {
                playback: Playback::Paused,
                fullscreen: false,
                width: 960,
                height: 580,
            }),
            extra_screenshots: vec![],
            video: None,
            screenshot: Some("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jZ0sAAAAASUVORK5CYII=".into()),
        }
    }

    fn frame(color: [u8; 3]) -> String {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(16, 12, image::Rgb(color))
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        Report::encode_screenshot(bytes.get_ref()).unwrap()
    }

    #[test]
    fn gallery_survives_retry_as_one_public_png_in_selection_order() {
        let mut input = serde_json::to_value(report()).unwrap();
        input["screenshot"] = frame([255, 0, 0]).into();
        input["extra_screenshots"] = serde_json::json!([frame([0, 0, 255])]);
        let (port, requests, worker) = fixture(vec![
            ("503 Service Unavailable", "{}"),
            (
                "201 Created",
                r#"{"issue_number":17,"issue_url":"https://git.oklabs.uk/BeFeast/ok-player/issues/17"}"#,
            ),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let first = Outbox::loopback(dir.path(), port);
        let error = first
            .submit(None, serde_json::from_value(input.clone()).unwrap())
            .err()
            .unwrap();
        let (headers, body) = requests.recv().unwrap();
        let png = field(&headers, &body, "screenshot");
        let image = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(image.get_pixel(8, 5).0, [255, 0, 0]);
        assert_eq!(image.get_pixel(8, image.height() - 5).0, [0, 0, 255]);
        assert_eq!(
            String::from_utf8_lossy(&body)
                .matches("name=\"screenshot\"")
                .count(),
            1
        );
        let reopened = Outbox::loopback(dir.path(), port);
        let draft = reopened.form().unwrap().draft.unwrap();
        assert_eq!(serde_json::to_value(&draft.report).unwrap(), input);
        reopened.submit(error.token, draft.report).unwrap();
        let (h2, b2) = requests.recv().unwrap();
        assert_eq!(field(&h2, &b2, "screenshot"), png);
        assert_eq!(
            field(&h2, &b2, "report_id"),
            field(&headers, &body, "report_id")
        );
        assert!(reopened.form().unwrap().draft.is_none());
        worker.join().unwrap();
    }

    #[test]
    fn gallery_rejects_invalid_inputs_and_rebuilds_after_removal() {
        let mut report = report();
        let legacy = serde_json::to_value(&report).unwrap();
        assert!(legacy.get("extra_screenshots").is_none());
        assert_eq!(
            serde_json::from_value::<Report>(legacy)
                .unwrap()
                .screenshot_bytes()
                .unwrap(),
            report.screenshot_bytes().unwrap()
        );
        report.screenshot = Some(frame([255, 0, 0]));
        report.extra_screenshots = vec![frame([0, 255, 0]); 4];
        assert!(report.screenshot_bytes().is_err());
        report.extra_screenshots.pop();
        let sheet = report.screenshot_bytes().unwrap().unwrap();
        let image = image::load_from_memory(&sheet).unwrap();
        assert_eq!((image.width(), image.height()), (40, 32));
        let saved = gallery::Upload::new(&report, &sheet);
        assert_eq!(saved.restore(&report).unwrap(), sheet);
        report.extra_screenshots.pop();
        assert!(saved.restore(&report).is_err());
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), 0);
        let original = outbox.submit(None, report.clone()).err().unwrap();
        assert!(outbox.read().unwrap().upload_png.is_some());
        report.extra_screenshots.clear();
        let retry = outbox.submit(original.token, report.clone()).err().unwrap();
        assert!(outbox.read().unwrap().upload_png.is_none());
        outbox.discard(retry.token.unwrap()).unwrap();
        report
            .extra_screenshots
            .push(STANDARD.encode(PNG_SIGNATURE));
        assert!(report.screenshot_bytes().is_err());
        assert!(outbox.submit(None, report).is_err());
        assert!(outbox.form().unwrap().draft.is_none());
    }

    #[test]
    fn gallery_import_removes_metadata_and_bounds_preview_and_decode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private-name.png");
        let mut bytes = decode_png(&frame([1, 2, 3])).unwrap();
        bytes.extend_from_slice(b"private trailer");
        fs::write(&path, bytes).unwrap();
        let clean = gallery::import_screenshot(&path).unwrap();
        assert!(!decode_png(&clean).unwrap().ends_with(b"private trailer"));
        let thumb = image::load_from_memory(&gallery::preview(&clean).unwrap()).unwrap();
        assert!(thumb.width() <= 192 && thumb.height() <= 128);
        image::RgbaImage::from_pixel(2, 2, image::Rgba([13, 14, 15, 0]))
            .save(&path)
            .unwrap();
        let scrubbed = decode_png(&gallery::import_screenshot(&path).unwrap()).unwrap();
        let pixels = image::load_from_memory(&scrubbed).unwrap().into_rgba8();
        assert_eq!(pixels.get_pixel(0, 0).0, [0; 4]);
        image::RgbImage::new(4097, 1).save(&path).unwrap();
        assert!(gallery::import_screenshot(&path).is_err());
        fs::File::create(&path)
            .unwrap()
            .set_len(MAX_SCREENSHOT as u64 + 1)
            .unwrap();
        assert!(gallery::import_screenshot(&path).is_err());
    }

    #[test]
    fn video_retries_the_selected_recording_without_exposing_its_path() {
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private-meeting.mp4");
        let bytes = b"\0\0\0\x14ftypisom\0\0\0\x01mp42recording";
        fs::write(&path, bytes).unwrap();
        let mut input = serde_json::to_value(report()).unwrap();
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        input["video"] =
            serde_json::json!({"kind":"mp4","source":path,"size":bytes.len(),"digest":digest});
        let (port, requests, worker) = fixture(vec![
            ("503 Service Unavailable", "{}"),
            ("201 Created", PRIVATE_RECEIPT),
        ]);
        let outbox = Outbox::loopback(dir.path(), port);
        let error = outbox
            .submit(None, serde_json::from_value(input).unwrap())
            .err()
            .unwrap();
        let (headers, body) = requests.recv().unwrap();
        assert_eq!(field(&headers, &body, "video"), bytes);
        let raw = String::from_utf8_lossy(&body);
        assert!(raw.contains("filename=\"video.mp4\"\r\nContent-Type: video/mp4"));
        assert!(!raw.contains("private-meeting") && !raw.contains("digest"));
        let form = serde_json::to_string(&outbox.form().unwrap()).unwrap();
        let state = fs::read_to_string(&outbox.path).unwrap();
        for data in [&form, &state] {
            assert!(!data.contains("private-meeting") && !data.contains("recording"));
        }
        fs::remove_file(&path).unwrap();
        let reopened = Outbox::loopback(dir.path(), port);
        let draft = reopened.form().unwrap().draft.unwrap();
        reopened.submit(error.token, draft.report).unwrap();
        let (headers2, body2) = requests.recv().unwrap();
        assert_eq!(field(&headers2, &body2, "video"), bytes);
        assert_eq!(
            field(&headers2, &body2, "report_id"),
            field(&headers, &body, "report_id")
        );
        assert!(reopened.form().unwrap().draft.is_none());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        worker.join().unwrap();
    }

    #[test]
    fn video_checks_selection_and_durable_copy_before_posting() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("private.mov");
        let original = b"\0\0\0\x14ftypqt  \0\0\0\x01qt  first";
        fs::write(&source, original).unwrap();
        let video = Video::select(&source).unwrap();
        assert_eq!(video.part(), ("video.mov", "video/quicktime"));
        let mut report = report();
        report.video = Some(video);
        let outbox = Outbox::loopback(dir.path(), 0);
        fs::write(&source, b"\0\0\0\x14ftypqt  \0\0\0\x01qt  other").unwrap();
        assert!(
            outbox
                .submit(None, report.clone())
                .err()
                .unwrap()
                .token
                .is_none()
        );
        assert!(outbox.form().unwrap().draft.is_none());
        fs::write(&source, original).unwrap();
        let orphan = outbox.recording(Uuid::new_v4());
        fs::write(&orphan, original).unwrap();
        let token = outbox
            .submit(None, report.clone())
            .err()
            .unwrap()
            .token
            .unwrap();
        assert!(!orphan.exists());
        let state = outbox.read().unwrap();
        let saved = outbox.recording(state.video_id.unwrap());
        assert_eq!(fs::read(&saved).unwrap(), original);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(saved.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        fs::write(&saved, b"\0\0\0\x14ftypqt  \0\0\0\x01qt  other").unwrap();
        assert!(
            outbox
                .submit(Some(token), report)
                .err()
                .unwrap()
                .token
                .is_none()
        );
        assert!(outbox.detach_video(Uuid::new_v4()).is_err());
        assert!(saved.exists());
        let next = outbox.detach_video(token).unwrap();
        assert_ne!(token, next);
        assert!(!saved.exists());
        assert_eq!(outbox.read().unwrap().report_id, state.report_id);
        let draft = outbox.form().unwrap().draft.unwrap();
        assert!(draft.report.video.is_none());
        assert!(draft.report.screenshot.is_some());
        assert!(outbox.discard(token).is_err());
        outbox.discard(next).unwrap();
        assert_eq!(fs::read(&source).unwrap(), original);
    }

    #[test]
    fn video_rejects_wrong_type_size_and_links_and_cleans_up_on_discard() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.WEBM");
        fs::write(&path, b"some text, not a recording").unwrap();
        assert!(Video::select(&path).is_err());
        fs::write(&path, b"\x1a\x45\xdf\xa3current-video").unwrap();
        let video = Video::select(&path).unwrap();
        assert_eq!(video.part(), ("video.webm", "video/webm"));
        #[cfg(unix)]
        {
            let link = dir.path().join("link.webm");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(Video::select(&link).is_err());
        }
        let outbox = Outbox::loopback(dir.path(), 0);
        let mut report = report();
        report.video = Some(video);
        let token = outbox.submit(None, report).err().unwrap().token.unwrap();
        let saved = outbox.recording(outbox.read().unwrap().video_id.unwrap());
        outbox.discard(token).unwrap();
        assert!(!saved.exists());
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(90_000_001)
            .unwrap();
        assert!(Video::select(&path).is_err());
    }

    type Request = (String, Vec<u8>);

    fn fixture(
        responses: Vec<(&'static str, &'static str)>,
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
                sender.send((headers, bytes)).unwrap();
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

    const PRIVATE_RECEIPT: &str = r#"{"issue_number":17,"issue_url":"https://git.oklabs.uk/BeFeast/ok-player/issues/17","ticket":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#;

    #[test]
    fn confirmed_receipt_survives_reopen_without_exposing_credentials_to_shells() {
        let (port, requests, worker) = fixture(vec![("201 Created", PRIVATE_RECEIPT)]);
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), port);
        let receipt = outbox.submit(None, report()).unwrap();
        let (headers, body) = requests.recv().unwrap();
        let report_id = String::from_utf8(field(&headers, &body, "report_id")).unwrap();
        let ticket = "a".repeat(64);
        let reopened = Outbox::loopback(dir.path(), port);
        let form = serde_json::to_value(reopened.form().unwrap()).unwrap();
        for public in [form.to_string(), serde_json::to_string(&receipt).unwrap()] {
            assert!(!public.contains(&report_id) && !public.contains(&ticket));
        }
        assert_eq!(form["history"][0]["issue_number"], 17);
        assert_eq!(form["history"][0]["state"], "received");
        assert!(form["draft"].is_null());
        assert!(requests.try_recv().is_err());
        worker.join().unwrap();
    }

    const AVAILABLE: &str =
        r#"{"issue_number":17,"revision":2,"state":"available","version":"1.0-beta"}"#;

    #[test]
    fn release_notice_survives_reopen_and_only_acknowledges_the_displayed_revision() {
        let (port, requests, worker) = fixture(vec![
            ("201 Created", PRIVATE_RECEIPT),
            ("200 OK", AVAILABLE),
            (
                "200 OK",
                r#"{"issue_number":17,"revision":3,"state":"returned","version":"1.0-beta"}"#,
            ),
            (
                "200 OK",
                r#"{"issue_number":17,"revision":4,"state":"available","version":"1.1"}"#,
            ),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), port);
        assert!(outbox.release_notices().unwrap().is_empty());
        assert!(!outbox.path.exists());
        outbox.submit(None, report()).unwrap();
        let shown = outbox.release_notices().unwrap();
        assert_eq!(
            shown,
            vec![serde_json::from_str::<Progress>(AVAILABLE).unwrap()]
        );
        let reopened = Outbox::loopback(dir.path(), port);
        assert_eq!(reopened.release_notices().unwrap(), shown);
        reopened.releases_seen(&shown).unwrap();
        assert!(outbox.release_notices().unwrap().is_empty());
        assert_eq!(
            outbox.answer(&shown[0], false).unwrap().state,
            Stage::Returned
        );
        assert!(outbox.release_notices().unwrap().is_empty());
        let next = reopened.refresh_progress(17).unwrap();
        outbox.releases_seen(&shown).unwrap();
        assert_eq!(outbox.release_notices().unwrap(), vec![next]);
        outbox.forget_receipt(17).unwrap();
        assert!(reopened.release_notices().unwrap().is_empty());
        worker.join().unwrap();
        assert_eq!(requests.try_iter().count(), 4);
    }

    #[test]
    fn release_checks_back_off_on_failure_and_leave_pending_reports_alone() {
        let (port, requests, worker) = fixture(vec![
            ("201 Created", PRIVATE_RECEIPT),
            ("503 Service Unavailable", "{}"),
            (
                "200 OK",
                r#"{"issue_number":17,"revision":1,"state":"in-progress"}"#,
            ),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), port);
        outbox.submit(None, report()).unwrap();
        assert!(outbox.release_notices().unwrap().is_empty());
        assert!(outbox.release_notices().unwrap().is_empty());
        assert_eq!(outbox.form().unwrap().history[0].state, Stage::Received);
        assert_eq!(
            outbox.refresh_progress(17).unwrap().state,
            Stage::InProgress
        );
        worker.join().unwrap();
        assert_eq!(requests.try_iter().count(), 3);
        let mut saved = outbox.read().unwrap();
        saved.draft = Some(Draft {
            token: Uuid::new_v4(),
            report: report(),
            message: "offline".into(),
        });
        outbox.save(&saved).unwrap();
        let before = std::fs::read(&outbox.path).unwrap();
        assert!(outbox.release_notices().unwrap().is_empty());
        assert_eq!(std::fs::read(&outbox.path).unwrap(), before);
    }

    #[test]
    fn conflicting_receipt_warns_without_retrying_or_replacing_private_access() {
        let (port, requests, worker) = fixture(vec![
            ("201 Created", PRIVATE_RECEIPT),
            ("200 OK", AVAILABLE),
            ("201 Created", PRIVATE_RECEIPT),
            ("200 OK", AVAILABLE),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), port);
        let first = serde_json::to_value(outbox.submit(None, report()).unwrap()).unwrap();
        assert!(first.get("history_warning").is_none());
        let (headers, body) = requests.recv().unwrap();
        let original = field(&headers, &body, "report_id");
        let shown = outbox.refresh_progress(17).unwrap();
        let (_, access) = requests.recv().unwrap();
        let second = serde_json::to_value(outbox.submit(None, report()).unwrap()).unwrap();
        let (headers, body) = requests.recv().unwrap();
        assert_ne!(field(&headers, &body, "report_id"), original);
        assert_eq!(first["issue_url"], second["issue_url"]);
        assert!(
            second["history_warning"]
                .as_str()
                .is_some_and(|s| s.contains("My Feedback"))
        );
        assert!(!second.to_string().contains(&"a".repeat(64)));
        let reopened = Outbox::loopback(dir.path(), port);
        let saved = reopened.form().unwrap();
        assert!(saved.draft.is_none());
        assert_eq!(saved.history, vec![shown]);
        reopened.refresh_progress(17).unwrap();
        assert_eq!(requests.recv().unwrap().1, access);
        worker.join().unwrap();
    }

    #[test]
    fn replay_preserves_progress_and_rejects_mismatched_tickets_and_issue_numbers() {
        let mut state = State::default();
        let id = Uuid::new_v4();
        let wire = |number: u64, ticket: &str| {
            serde_json::from_value(serde_json::json!({
                "issue_number": number, "issue_url": format!("{ISSUE_BASE}{number}"),
                "ticket": ticket, "history_warning": "untrusted",
            }))
            .unwrap()
        };
        let ticket = "a".repeat(64);
        assert!(
            state
                .remember(wire(17, &ticket), id)
                .history_warning
                .is_none()
        );
        let available = serde_json::from_str::<Progress>(AVAILABLE).unwrap();
        state.history[0].progress = available.clone();
        assert!(
            state
                .remember(wire(17, &ticket), id)
                .history_warning
                .is_none()
        );
        for reply in [wire(17, &"b".repeat(64)), wire(18, &ticket)] {
            assert!(state.remember(reply, id).history_warning.is_some());
        }
        assert_eq!(state.history.len(), 1);
        assert_eq!(state.history[0].progress, available);
        let mut other = State::default();
        let largest = i64::MAX as u64;
        assert!(
            other
                .remember(wire(largest, &ticket), id)
                .history_warning
                .is_none()
        );
        assert!(
            other
                .remember(wire(largest + 1, &ticket), Uuid::new_v4())
                .history_warning
                .is_some()
        );
        assert_eq!(other.history.len(), 1);
    }

    #[test]
    fn feedback_answers_only_the_displayed_release_using_the_original_credentials() {
        for (fixed, expected, response) in [
            (
                false,
                "returned",
                r#"{"issue_number":17,"revision":3,"state":"returned","version":"1.0-beta"}"#,
            ),
            (
                true,
                "verified",
                r#"{"issue_number":17,"revision":3,"state":"verified","version":"1.0-beta"}"#,
            ),
        ] {
            let (port, requests, worker) = fixture(vec![
                ("201 Created", PRIVATE_RECEIPT),
                ("200 OK", AVAILABLE),
                ("200 OK", response),
            ]);
            let dir = tempfile::tempdir().unwrap();
            let outbox = Outbox::loopback(dir.path(), port);
            outbox.submit(None, report()).unwrap();
            let (headers, body) = requests.recv().unwrap();
            let report_id = String::from_utf8(field(&headers, &body, "report_id")).unwrap();
            let reopened = Outbox::loopback(dir.path(), port);
            let received = reopened.form().unwrap().history.remove(0);
            assert!(reopened.answer(&received, fixed).is_err());
            assert!(reopened.refresh_progress(18).is_err());
            let available = reopened.refresh_progress(17).unwrap();
            let mut stale = available.clone();
            stale.revision += 1;
            assert!(reopened.answer(&stale, fixed).is_err());
            stale = available.clone();
            stale.version = Some("2.0".into());
            assert!(reopened.answer(&stale, fixed).is_err());
            let result = reopened.answer(&available, fixed).unwrap();
            assert_eq!(serde_json::to_value(&result).unwrap()["state"], expected);
            assert!(reopened.answer(&available, fixed).is_err());
            assert!(outbox.form().unwrap().history == vec![result]);
            for action in ["status", expected] {
                let (headers, body) = requests.recv().unwrap();
                assert!(headers.starts_with("POST /api/feedback/ok-player/progress HTTP/"));
                assert!(!headers.contains(&report_id) && !headers.contains(&"a".repeat(64)));
                let mut expected_body = serde_json::json!({
                    "report_id": report_id, "ticket": "a".repeat(64), "action": action
                });
                if action != "status" {
                    expected_body["revision"] = 2.into();
                    expected_body["version"] = "1.0-beta".into();
                }
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                    expected_body
                );
            }
            worker.join().unwrap();
            outbox.forget_receipt(17).unwrap();
            assert!(reopened.form().unwrap().history.is_empty());
            assert!(reopened.refresh_progress(17).is_err());
        }
    }

    #[test]
    fn stale_wrong_issue_and_conflicting_replies_cannot_replace_the_current_release() {
        let (port, requests, worker) = fixture(vec![
            ("201 Created", PRIVATE_RECEIPT),
            ("200 OK", AVAILABLE),
            (
                "200 OK",
                r#"{"issue_number":99,"revision":3,"state":"verified","version":"1.0-beta"}"#,
            ),
            (
                "200 OK",
                r#"{"issue_number":17,"revision":1,"state":"in-progress"}"#,
            ),
            (
                "200 OK",
                r#"{"issue_number":17,"revision":2,"state":"available","version":"1.1"}"#,
            ),
            (
                "200 OK",
                r#"{"issue_number":17,"revision":3,"state":"available","version":"bad url"}"#,
            ),
            ("409 Conflict", "{}"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), port);
        outbox.submit(None, report()).unwrap();
        let shown = outbox.refresh_progress(17).unwrap();
        for _ in 0..4 {
            assert!(outbox.refresh_progress(17).is_err());
        }
        assert!(outbox.answer(&shown, true).is_err());
        assert!(outbox.form().unwrap().history == vec![shown]);
        worker.join().unwrap();
        assert_eq!(requests.try_iter().count(), 7);
    }

    #[test]
    fn expired_and_corrupt_receipts_do_not_block_pending_drafts() {
        let (port, requests, worker) = fixture(vec![
            ("201 Created", PRIVATE_RECEIPT),
            ("503 Unavailable", "{}"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), port);
        outbox.submit(None, report()).unwrap();
        let token = outbox.submit(None, report()).err().unwrap().token.unwrap();
        let mut saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&outbox.path).unwrap()).unwrap();
        saved["history"][0]["created"] = 1.into();
        saved["history"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"ticket":"invalid"}));
        fs::write(&outbox.path, serde_json::to_vec(&saved).unwrap()).unwrap();
        let reopened = Outbox::loopback(dir.path(), port);
        let form = reopened.form().unwrap();
        assert!(form.history.is_empty());
        assert_eq!(form.draft.unwrap().token, token);
        reopened.discard(token).unwrap();
        assert!(
            !fs::read_to_string(&outbox.path)
                .unwrap()
                .contains(&"a".repeat(64))
        );
        worker.join().unwrap();
        assert_eq!(requests.try_iter().count(), 2);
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
        let retry_key = field(&headers, &body, "report_id");
        let report_id = Uuid::try_parse_ascii(&retry_key).unwrap();
        assert_eq!(report_id.get_version_num(), 4);
        assert_ne!(retry_key, id);
        let meta: serde_json::Value =
            serde_json::from_slice(&field(&headers, &body, "meta")).unwrap();
        assert_eq!(meta["os"], "linux");
        assert_eq!(meta.as_object().unwrap().len(), 7);
        let log: serde_json::Value =
            serde_json::from_slice(&field(&headers, &body, "log")).unwrap();
        assert_eq!(log["playback"], "paused");
        assert_eq!(
            field(&headers, &body, "screenshot"),
            report.screenshot_bytes().unwrap().unwrap()
        );

        let reopened = Outbox::loopback(dir.path(), port);
        let draft = reopened.form().unwrap().draft.unwrap();
        assert_eq!(draft.message, error.message);
        assert_eq!(Some(draft.token), error.token);
        assert_ne!(report_id, draft.token);
        assert!(
            !serde_json::to_string(&draft)
                .unwrap()
                .contains(&report_id.to_string())
        );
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
        assert_eq!(field(&headers, &body, "report_id"), retry_key);
        worker.join().unwrap();
    }

    #[test]
    fn shared_contract_rejects_oversized_metadata_before_staging() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), 0);
        let mut input = report();
        input.meta.source = "a".repeat(16385);
        let failure = outbox.submit(None, input).err().unwrap();
        assert!(failure.token.is_none());
        assert!(outbox.form().unwrap().draft.is_none());
    }

    #[test]
    fn shared_contract_preserves_retry_after_when_reopening_a_legacy_draft() {
        let dir = tempfile::tempdir().unwrap();
        let (port, requests, worker) =
            fixture(vec![("429 Too Many Requests\r\nRetry-After: 3600", "{}")]);
        let outbox = Outbox::loopback(dir.path(), port);
        let token = Uuid::new_v4();
        let original = report();
        let legacy = serde_json::json!({
            "reporter_name":"", "draft":{"token":token, "message":"Pending", "report":original}
        });
        fs::write(&outbox.path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let draft = outbox.form().unwrap().draft.unwrap();
        let first = outbox.submit(Some(token), draft.report).err().unwrap();
        let (headers, body) = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        worker.join().unwrap();
        let saved = fs::read(&outbox.path).unwrap();
        let reopened = Outbox::loopback(dir.path(), port);
        let draft = reopened.form().unwrap().draft.unwrap();
        assert_eq!(first.token, Some(draft.token));
        let blocked = reopened.submit(first.token, draft.report).err().unwrap();
        assert_eq!(blocked.token, first.token);
        assert!(blocked.message.contains("rate limited"));
        assert_eq!(fs::read(&outbox.path).unwrap(), saved);
        assert_eq!(
            field(&headers, &body, "report_id"),
            reopened
                .read()
                .unwrap()
                .report_id
                .unwrap()
                .to_string()
                .as_bytes()
        );
        reopened.discard(draft.token).unwrap();
        assert!(reopened.form().unwrap().draft.is_none());
    }

    #[test]
    fn damaged_retry_key_preserves_discard_handle_without_creating_another_issue() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::loopback(dir.path(), 0);
        let token = Uuid::new_v4();
        let id = Uuid::new_v4();
        outbox
            .save(&State {
                delivery: DeliveryState::Draft,
                upload_png: None,
                video_id: None,
                history: Vec::new(),
                install_id: Some(id),
                report_id: Some(id),
                draft: Some(Draft {
                    token,
                    report: report(),
                    message: UNCERTAIN.into(),
                }),
                reporter_name: String::new(),
            })
            .unwrap();
        let error = outbox.submit(Some(token), report()).err().unwrap();
        assert_eq!(error.token, Some(token));
        assert!(error.message.contains("Discard draft"));
        assert_eq!(outbox.read().unwrap().report_id, Some(id));
        outbox.discard(token).unwrap();
        assert!(outbox.read().unwrap().report_id.is_none());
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
        outbox.discard(draft.token).unwrap();
        assert!(outbox.form().unwrap().draft.is_none());
    }
}
