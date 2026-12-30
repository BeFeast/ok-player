//! Opt-in client for the shared YouTube replay library. Call on a worker thread.

use std::io::{self, Read, Seek};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use ureq::http::{Response, Uri, header::HeaderValue};

use crate::replay_cache::{ReplayCache, ReplayIntegrityVerdict, verify_pinned_candidate};
use crate::url_resolver::ResolvedUrlStream;
use crate::youtube_access::youtube_video_id;

const VIDEOS: &str = "/v1/videos";
const PLAYBACK_THRESHOLD: Duration = Duration::from_secs(60);
const MAX_SAMPLE_GAP: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Hash, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct VideoId(String);

impl VideoId {
    pub fn from_url(url: &str) -> Option<Self> {
        youtube_video_id(url).and_then(|id| Self::try_from(id).ok())
    }

    pub fn watch_url(&self) -> String {
        format!("https://www.youtube.com/watch?v={}", self.0)
    }

    fn path(&self) -> String {
        format!("{VIDEOS}/{}", self.0)
    }

    fn file_path(&self) -> String {
        format!("{}/file", self.path())
    }
}

impl TryFrom<String> for VideoId {
    type Error = &'static str;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        if id.len() == 11
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
        {
            Ok(Self(id))
        } else {
            Err("Invalid YouTube video ID")
        }
    }
}

impl From<VideoId> for String {
    fn from(id: VideoId) -> String {
        id.0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Metadata {
    pub title: Option<String>,
    pub channel: Option<String>,
    pub channel_id: Option<String>,
    pub description: Option<String>,
    pub published_at: Option<String>,
    pub duration_ms: Option<u64>,
    pub chapters: Vec<Chapter>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chapter {
    pub start_ms: u64,
    pub title: String,
}

pub fn milliseconds(seconds: f64) -> Option<u64> {
    (seconds.is_finite() && seconds >= 0.0).then(|| (seconds * 1000.0).round() as u64)
}

pub fn resume_position(position_ms: u64, duration_ms: Option<u64>) -> u64 {
    match duration_ms {
        Some(duration)
            if duration > 0
                && position_ms >= duration.saturating_sub((duration / 20).min(30_000)) =>
        {
            0
        }
        _ => position_ms,
    }
}

/// The revision this device watched and the last write whose reply it has not seen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressCursor {
    revision: u64,
    attempted: Option<u64>,
}

impl ProgressCursor {
    pub fn new(revision: u64) -> Self {
        Self {
            revision,
            attempted: None,
        }
    }

    /// Adopt an acknowledged write even when the response was lost. A different newer
    /// position belongs to another viewing session and invalidates local pending progress.
    pub fn reconcile(&mut self, video: &Video) -> bool {
        let Some(revision) = video.progress_revision else {
            return false;
        };
        if revision == self.revision {
            return true;
        }
        if revision > self.revision && self.attempted == Some(video.position_ms) {
            *self = Self::new(revision);
            return true;
        }
        false
    }

    pub fn attempt(&mut self, position_ms: u64) -> u64 {
        self.attempted = Some(position_ms);
        self.revision
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }
}

impl Metadata {
    pub fn from_stream(stream: &ResolvedUrlStream) -> Self {
        let youtube = stream.youtube.as_ref();
        fn bounded(value: Option<&str>, bytes: usize) -> Option<String> {
            value.map(|text| text[..text.floor_char_boundary(bytes.min(text.len()))].to_owned())
        }

        let mut chapters = Vec::new();
        for chapter in &stream.chapters {
            let (Some(start_ms), Some(title)) = (
                milliseconds(chapter.start),
                bounded(chapter.title.as_deref(), 512),
            ) else {
                continue;
            };
            if chapters
                .last()
                .is_none_or(|last: &Chapter| last.start_ms < start_ms)
            {
                chapters.push(Chapter { start_ms, title });
                if chapters.len() == 300 {
                    break;
                }
            }
        }
        Self {
            title: bounded(stream.title.as_deref(), 512),
            channel: bounded(
                youtube.and_then(|video| video.details.channel.as_deref()),
                256,
            ),
            description: bounded(
                youtube.and_then(|video| video.description.as_deref()),
                32000,
            ),
            published_at: youtube.and_then(|video| video.details.published.clone()),
            duration_ms: stream.duration.and_then(milliseconds),
            chapters,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Queued,
    Downloading,
    NeedsUpload,
    Uploading,
    Ready,
    Saved,
}

impl State {
    pub fn playable(self) -> bool {
        matches!(self, Self::Ready | Self::Saved)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceError {
    pub code: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Video {
    pub id: VideoId,
    pub state: State,
    #[serde(default)]
    pub metadata: Metadata,
    #[serde(default)]
    pub position_ms: u64,
    #[serde(default)]
    pub progress_revision: Option<u64>,
    pub file_url: Option<String>,
    pub error: Option<ServiceError>,
}

impl Video {
    pub fn resume_seconds(&self) -> f64 {
        resume_position(self.position_ms, self.metadata.duration_ms) as f64 / 1000.0
    }

    pub fn needs_upload(&self) -> bool {
        self.state == State::NeedsUpload
            && !self
                .error
                .as_ref()
                .is_some_and(|error| error.code == "live_unsupported")
    }
}

/// Tracks played time from observations, excluding pauses, stalls and gaps in observation.
#[derive(Clone, Default)]
pub struct WatchTime {
    elapsed: Duration,
    was_playing: bool,
}

impl WatchTime {
    pub fn sample(&mut self, since_last_sample: Duration, playing: bool) -> bool {
        if playing && self.was_playing && since_last_sample <= MAX_SAMPLE_GAP {
            self.elapsed += since_last_sample;
        }
        self.was_playing = playing;
        self.elapsed >= PLAYBACK_THRESHOLD
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Private,
    Unavailable,
    Status(u16),
    Response,
    File,
}

#[derive(Clone)]
pub struct Client {
    base: String,
    authorization: HeaderValue,
    agent: ureq::Agent,
    cancel: Arc<AtomicBool>,
}

impl Client {
    pub fn new(address: &str, token: &str, cancel: Arc<AtomicBool>) -> Result<Self, Error> {
        Self::connect(address, token, cancel, false)
    }

    fn connect(
        address: &str,
        token: &str,
        cancel: Arc<AtomicBool>,
        allow_test_http: bool,
    ) -> Result<Self, Error> {
        let base = address.trim().trim_end_matches('/');
        let uri: Uri = base.parse().map_err(|_| Error::Configuration)?;
        let host = uri.authority().ok_or(Error::Configuration)?;
        let local_test =
            allow_test_http && uri.scheme_str() == Some("http") && host.host() == "127.0.0.1";
        if !(uri.scheme_str() == Some("https") || local_test)
            || host.as_str().contains('@')
            || !uri.path().is_empty() && uri.path() != "/"
            || uri.query().is_some()
            || token.is_empty()
            || !token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._~+/=".contains(&c))
        {
            return Err(Error::Configuration);
        }
        let mut authorization =
            HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| Error::Configuration)?;
        authorization.set_sensitive(true);
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .max_redirects(0)
                .http_status_as_error(false)
                .timeout_connect(Some(Duration::from_millis(800)))
                .timeout_global(Some(Duration::from_secs(3)))
                .build(),
        );
        Ok(Self {
            base: base.to_owned(),
            authorization,
            agent,
            cancel,
        })
    }

    /// Give close a short bounded opportunity to persist the last public position.
    pub fn final_progress(&self, id: &VideoId, position_ms: u64, revision: u64) {
        if self.check_allowed().is_err() {
            return;
        }
        let payload = serde_json::json!({
            "position_ms": position_ms,
            "expected_revision": revision,
        })
        .to_string();
        let _ = self
            .agent
            .put(format!("{}{}/progress", self.base, id.path()))
            .header("Authorization", self.authorization.clone())
            .header("Content-Type", "application/json")
            .config()
            .timeout_connect(Some(Duration::from_millis(200)))
            .timeout_global(Some(Duration::from_millis(600)))
            .build()
            .send(payload.as_bytes());
    }

    fn check_allowed(&self) -> Result<(), Error> {
        if self.cancel.load(Ordering::Acquire) {
            Err(Error::Private)
        } else {
            Ok(())
        }
    }

    pub fn get(&self, id: &VideoId) -> Result<Option<Video>, Error> {
        self.check_allowed()?;
        let reply = self
            .agent
            .get(format!("{}{}", self.base, id.path()))
            .header("Authorization", self.authorization.clone())
            .call();
        match self.decode(reply) {
            Err(Error::Status(404)) => Ok(None),
            result => result.map(Some),
        }
    }

    pub fn list(&self) -> Result<Vec<Video>, Error> {
        #[derive(Deserialize)]
        struct Collection {
            videos: Vec<Video>,
        }
        self.check_allowed()?;
        let reply = self
            .agent
            .get(format!("{}{VIDEOS}", self.base))
            .header("Authorization", self.authorization.clone())
            .call();
        self.decode::<Collection>(reply)
            .map(|collection| collection.videos)
    }

    pub fn request_copy(
        &self,
        id: &VideoId,
        max_height: Option<u64>,
        metadata: &Metadata,
    ) -> Result<Video, Error> {
        self.check_allowed()?;
        let mut request = serde_json::json!({"url": id.watch_url(), "metadata": metadata});
        if let Some(height) = max_height {
            request["max_height"] = height.min(4320).into();
        }
        let reply = self
            .agent
            .post(format!("{}{VIDEOS}", self.base))
            .header("Authorization", self.authorization.clone())
            .header("Content-Type", "application/json")
            .send(request.to_string().as_bytes());
        self.decode(reply)
    }

    pub fn progress(&self, id: &VideoId, position_ms: u64) -> Result<(), Error> {
        self.put(
            id,
            "progress",
            &serde_json::json!({"position_ms": position_ms}).to_string(),
        )
        .map(|_| ())
    }

    pub fn conditional_progress(
        &self,
        id: &VideoId,
        position_ms: u64,
        expected_revision: u64,
    ) -> Result<Video, Error> {
        let body = serde_json::json!({
            "position_ms": position_ms,
            "expected_revision": expected_revision,
        })
        .to_string();
        self.decode(Ok(self.put(id, "progress", &body)?))
    }

    pub fn save(&self, id: &VideoId) -> Result<Video, Error> {
        let reply = self.put(id, "saved", "")?;
        self.decode(Ok(reply))
    }

    fn put(
        &self,
        id: &VideoId,
        operation: &str,
        payload: &str,
    ) -> Result<Response<ureq::Body>, Error> {
        self.check_allowed()?;
        self.response(
            self.agent
                .put(format!("{}{}/{operation}", self.base, id.path()))
                .header("Authorization", self.authorization.clone())
                .header("Content-Type", "application/json")
                .send(payload.as_bytes()),
        )
    }

    pub fn delete(&self, id: &VideoId) -> Result<(), Error> {
        self.check_allowed()?;
        self.response(
            self.agent
                .delete(format!("{}{}", self.base, id.path()))
                .header("Authorization", self.authorization.clone())
                .call(),
        )
        .map(|_| ())
    }

    /// Project only playable records and only the expected same-origin file route.
    /// Keep the authorization out of the URL and out of persistent playback history.
    fn playback_url(&self, video: &Video) -> Option<String> {
        self.check_allowed().ok()?;
        let expected = video.id.file_path();
        if !video.state.playable() || video.file_url.as_deref() != Some(expected.as_str()) {
            return None;
        }
        Some(format!("{}{expected}", self.base))
    }

    pub fn upload_cached(
        &self,
        id: &VideoId,
        cache: &ReplayCache,
        format: Option<&str>,
    ) -> Result<Option<Video>, Error> {
        self.check_allowed()?;
        let Some(candidate) = cache
            .acquire_pinned_for_format(&id.watch_url(), format)
            .map_err(|_| Error::File)?
        else {
            return Ok(None);
        };
        if !candidate.public_download {
            return Ok(None);
        }
        if verify_pinned_candidate(&candidate, &self.cancel) != ReplayIntegrityVerdict::Verified {
            return Err(Error::File);
        }
        let mime = match candidate.extension.as_str() {
            "mp4" => "video/mp4",
            "mkv" => "video/x-matroska",
            "webm" => "video/webm",
            _ => return Err(Error::File),
        };
        let mut file = cache
            .open_pinned_for_read(&candidate)
            .map_err(|_| Error::File)?;
        // Replay Cache's fingerprint includes the length as a prefix. The service
        // verifies the raw upload bytes, so compute its checksum on the pinned FD.
        let mut hash = Sha256::new();
        let mut reader = CancelReader {
            file: &mut file,
            cancel: &self.cancel,
        };
        let mut buffer = vec![0; 64 * 1024];
        let mut bytes = 0;
        loop {
            let read = reader.read(&mut buffer).map_err(|_| Error::File)?;
            if read == 0 {
                break;
            }
            bytes += read as u64;
            hash.update(&buffer[..read]);
        }
        if bytes != candidate.bytes {
            return Err(Error::File);
        }
        file.rewind().map_err(|_| Error::File)?;
        let hash: String = hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        self.upload(id, mime, bytes, &hash, file).map(Some)
    }

    fn upload(
        &self,
        id: &VideoId,
        mime: &str,
        size: u64,
        hash: &str,
        file: impl Read,
    ) -> Result<Video, Error> {
        self.check_allowed()?;
        let mut reader = CancelReader {
            file: file.take(size),
            cancel: &self.cancel,
        };
        let reply = self
            .agent
            .put(format!("{}{}", self.base, id.file_path()))
            .header("Authorization", self.authorization.clone())
            .header("Content-Type", mime)
            .header("Content-Length", size.to_string())
            .header("X-Content-SHA256", hash)
            .config()
            .timeout_global(Some(Duration::from_secs(1800)))
            .timeout_send_body(Some(Duration::from_secs(600)))
            .build()
            .send(ureq::SendBody::from_reader(&mut reader));
        self.decode(reply)
    }

    fn response(
        &self,
        reply: Result<Response<ureq::Body>, ureq::Error>,
    ) -> Result<Response<ureq::Body>, Error> {
        self.check_allowed()?;
        let reply = reply.map_err(|_| Error::Unavailable)?;
        if reply.status().is_success() {
            Ok(reply)
        } else {
            Err(Error::Status(reply.status().as_u16()))
        }
    }

    fn decode<T: DeserializeOwned>(
        &self,
        reply: Result<Response<ureq::Body>, ureq::Error>,
    ) -> Result<T, Error> {
        let reply = self.response(reply)?;
        let mut reader = reply.into_body().into_reader().take(8 * 1024 * 1024 + 1);
        let mut body = Vec::new();
        reader
            .read_to_end(&mut body)
            .map_err(|_| Error::Unavailable)?;
        self.check_allowed()?;
        if body.len() > 8 * 1024 * 1024 {
            return Err(Error::Response);
        }
        serde_json::from_slice(&body).map_err(|_| Error::Response)
    }
}

struct CancelReader<'a, R> {
    file: R,
    cancel: &'a AtomicBool,
}

impl<R: Read> Read for CancelReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::Error::other("Upload cancelled"));
        }
        self.file.read(buf)
    }
}

#[cfg(test)]
mod tests;

mod stream;
pub use stream::PlaybackStream;
