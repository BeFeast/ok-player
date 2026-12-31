//! Explicit subtitle imports for a local movie or Jellyfin Direct Play, and
//! transcription requests for the audio of a playing public YouTube video.
//! A window holds a validated preview or a single-use upload plan.
//! Credentials and audio never enter replies.
use crate::{
    cue_lines::{self, TimedWord, TokenKind},
    jellyfin, nfo_metadata,
    scribe_jobs::{Job, Reason, ScribeJobs, State, Upload},
    scribe_subtitles::{
        self, ScribeSubtitleConfig, ScribeSubtitleContext, ScribeSubtitleRequest,
        ScribeSubtitleState,
    },
    srt, subtitle_providers, time_code,
    youtube_access::{YoutubeVideo, is_video_title},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use ureq::http::{HeaderValue, Uri};

const MAX_BYTES: u64 = 8 * 1024 * 1024;
const ALREADY_SENT: &str = "This video is already at Scribe. Its text comes by itself.";
const INVALID: &str = "Check the subtitle request and try again.";
const MEDIA: &str = "Open a local media file first.";
const PROTECTED: &str = "Online subtitle services are unavailable in a private session.";
const TIMING: &str = "Expected Scribe segments.json with timed text in seconds.";
const CHANGED: &str = "The SRT changed after preview. Choose it again to review the new text.";
const NO_CUES: &str = "No readable timed subtitles were found.";
const SERVER: &str = "Enter the HTTPS origin of your Scribe server, without a path or credentials.";
const BAD_REPLY: &str = "Unexpected Scribe response. Check your server address.";
const MISSING: &str =
    "No matching job or timed transcript. Some Scribe transcripts have no timestamps.";
/// The whole sound left, and no answer came that says what became of it.
const UNSURE: &str =
    "Scribe may have received this video. Check its library before you send it again.";
const NOT_KEPT: &str = "Nothing was sent: the player could not write down what it sends. Check the free space and the permissions of its settings folder.";
const DENIED: &str = "Scribe denied access. Check the token and transcript owner.";
const LAN_UNREACHABLE: &str = "Could not reach Scribe on the trusted network.";
const LAN_DENIED: &str =
    "Scribe did not confirm trusted network access. Check your network or use a token.";
const UNREACHABLE: &str = "Could not reach Scribe. Check the server and connection.";
const PRIVATE_ADDRESS: &str = "Check the private network address for this Scribe server.";
const TOO_LARGE: &str = "The subtitle file exceeds 8 MiB.";
const SAVE_FAILED: &str =
    "Could not save subtitles beside the media. Check folder permissions and available space.";
const PREVIEW_FIRST: &str = "Preview the subtitles for this movie first.";
pub const CANCELED: &str = "Transcription canceled.";
const LENGTH: &str = "Transcribe a video from one second to four hours long.";
const AUDIO_STAGING: &str = "Could not prepare the audio for transcription.";
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize)]
struct Request {
    #[serde(default, deserialize_with = "present")]
    media: Option<PathBuf>,
    #[serde(default, deserialize_with = "present")]
    jellyfin: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    youtube: Option<bool>,
    private: bool,
    trusted_ip: Option<std::net::Ipv4Addr>,
    #[serde(flatten)]
    action: Action,
}

// An omitted source field is distinct from an explicitly supplied null.
fn present<'de, D, T>(value: D) -> std::result::Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(value).map(Some)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Suggest,
    Find {
        title: String,
        language: String,
        #[serde(default)]
        use_movie_id: bool,
        key: Option<String>,
    },
    Download {
        id: String,
    },
    Extract,
    Discard,
    Local {
        path: PathBuf,
        #[serde(default)]
        offset: f64,
    },
    Fetch {
        server: String,
        token: String,
        reference: String,
        #[serde(default)]
        offset: f64,
    },
    Prepare {
        server: String,
        token: String,
        start: String,
        end: String,
        duration: f64,
        /// The viewer has been told what is known of this video, and sends it all the same.
        #[serde(default)]
        again: bool,
    },
    Upload {
        server: String,
        token: String,
        audio: PathBuf,
    },
    Job {
        server: String,
        token: String,
        id: u64,
    },
    Save,
}

type Lookup = fn(&str, &str, Option<&str>, Option<&str>) -> Result<Value>;

struct Providers {
    search: Lookup,
    fetch: fn(&str) -> Result<String>,
}

impl Default for Providers {
    fn default() -> Self {
        Self {
            search: subtitle_providers::search,
            fetch: subtitle_providers::fetch,
        }
    }
}

/// Fetch the audio of a public video page into the given empty staging
/// directory and return the M4A or WebM file inside it. The flag is set on Cancel.
/// The shell supplies the cookie-free extractor; tests supply a fixture.
pub type TranscriptionAudio =
    Box<dyn Fn(&str, &Path, &AtomicBool) -> std::result::Result<PathBuf, &'static str> + Send>;

/// The playing YouTube video. Only its canonical page reaches the extractor and
/// only the public title, as the upload file name, reaches Scribe.
struct YouTubeItem {
    page: String,
    title: Option<String>,
    upload_name: String,
    audio: TranscriptionAudio,
}

#[derive(Default)]
pub struct SubtitleServices {
    providers: Providers,
    preview: Option<Preview>,
    upload: Option<UploadPlan>,
    stream: Option<String>,
    youtube: Option<YouTubeItem>,
    jobs: Option<ScribeJobs>,
    cancel: Arc<AtomicBool>,
    releases: Vec<Release>,
}
struct Release {
    id: String,
    target: Option<PathBuf>,
    language: String,
    provider: Provider,
}
enum Provider {
    Jellyfin(String),
    External(String),
}

struct UploadPlan {
    media: Option<PathBuf>,
    origin: String,
    ip: Option<std::net::Ipv4Addr>,
    start: f64,
    end: f64,
    audio: Option<tempfile::TempPath>,
    again: bool,
}

struct Preview {
    target: PreviewTarget,
    contents: String,
    scribe: bool,
}

enum PreviewTarget {
    SidecarFor(PathBuf),
    OnlineSidecarFor(PathBuf),
    ExistingSrt(PathBuf),
    /// The viewer's own file, played as a copy that lacks its reversed cues.
    CopyOf(PathBuf),
    Playback(String),
}

impl SubtitleServices {
    pub fn for_stream(uri: &str) -> Self {
        Self {
            stream: Some(uri.to_owned()),
            ..Self::default()
        }
    }

    /// Bind a new window to the playing YouTube video. Returns `None` for
    /// anything but a single public video page.
    pub fn for_youtube(page: &str, title: &str, audio: TranscriptionAudio) -> Option<Self> {
        let page = YoutubeVideo::from_page(page, None, None)?.page_url;
        Some(Self {
            youtube: Some(YouTubeItem {
                page,
                title: is_video_title(title).then(|| title.trim().to_owned()),
                upload_name: upload_name(title),
                audio,
            }),
            ..Self::default()
        })
    }

    /// Keep what is sent for a YouTube video in this directory of the player.
    pub fn remember_in(&mut self, directory: &Path) {
        self.jobs = Some(ScribeJobs::new(directory));
    }

    /// The job that this video has, or may have, at `server` already.
    fn known(&self, server: &str) -> Result<Option<Job>> {
        let (Some(jobs), Some(item)) = (&self.jobs, &self.youtube) else {
            return Ok(None);
        };
        jobs.find(&item.page, server).map_err(|_| NOT_KEPT)
    }

    /// Set from any thread to stop the running audio fetch or upload.
    #[must_use]
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    fn canceled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    fn find(
        &mut self,
        media: Option<PathBuf>,
        title: &str,
        language: &str,
        use_movie_id: bool,
        key: Option<&str>,
    ) -> Result<Value> {
        self.releases.clear();
        let stream = self.stream.as_deref().filter(|_| use_movie_id);
        // Do not fall back to a title search for a closed Direct Play stream.
        if self
            .stream
            .as_ref()
            .is_some_and(|s| jellyfin::subtitles(s, None).is_none())
        {
            return Err("Playback changed. Reopen Get Subtitles.");
        }
        let mut results = Vec::new();
        let mut notices = Vec::new();
        let mut add = |mut v: Value, provider: Provider| {
            let id = uuid::Uuid::new_v4().to_string();
            let lang = v["language"].as_str().unwrap_or("und").to_owned();
            self.releases.push(Release {
                id: id.clone(),
                target: media.clone(),
                language: lang,
                provider,
            });
            v["id"] = id.into();
            results.push(v);
        };
        let (plugins, public) = std::thread::scope(|scope| {
            let server = scope.spawn(|| {
                stream
                    .filter(|_| language != "all")
                    .map(|s| jellyfin::subtitle_lookup::search(s, language))
            });
            let imdb = stream.and_then(jellyfin::subtitle_lookup::imdb);
            let public = if stream.is_some_and(|s| jellyfin::subtitles(s, None).is_none()) {
                Err("Playback changed. Reopen Get Subtitles.")
            } else {
                (self.providers.search)(title, language, imdb.as_deref(), key)
            };
            (
                server
                    .join()
                    .unwrap_or(Some(Err("Could not check Jellyfin providers."))),
                public,
            )
        });
        match plugins {
            Some(Ok(rows)) => {
                for (key, row) in rows {
                    add(row, Provider::Jellyfin(key))
                }
            }
            Some(Err(reason)) => notices.push(reason.to_owned()),
            None => {}
        }
        match public {
            Ok(reply) => {
                if let Some(rows) = reply["results"].as_array() {
                    for row in rows {
                        if let Some(id) = row["id"].as_str() {
                            add(row.clone(), Provider::External(id.to_owned()));
                        }
                    }
                }
                if let Some(reason) = reply["notice"].as_str() {
                    notices.push(reason.to_owned())
                }
            }
            Err(reason) => notices.push(reason.to_owned()),
        }
        Ok(json!({"results":results,"notice":notices.join(" ")}))
    }

    /// Serialize requests per window, off the UI thread. Do not log either side.
    pub fn request(&mut self, request: &[u8]) -> Value {
        let Ok(request) = serde_json::from_slice(request) else {
            // Invalid messages must not leave an earlier confirmation armed.
            self.upload = None;
            self.preview = None;
            self.releases.clear();
            return json!({"error":INVALID});
        };
        self.dispatch(request)
            .unwrap_or_else(|message| json!({"error":message}))
    }

    fn dispatch(
        &mut self,
        Request {
            media,
            jellyfin,
            youtube,
            private,
            trusted_ip,
            action,
        }: Request,
    ) -> Result<Value> {
        let pending = self.upload.take();
        if private {
            self.releases.clear();
        }
        // Cancellation must also clean up the extracted M4A if the movie was
        // closed, moved or deleted while the confirmation was on screen.
        if matches!(action, Action::Discard) {
            self.preview = None;
            return Ok(json!({}));
        }
        // Only the shell knows the active Direct Play handoff or video page.
        // Neither enters a request.
        let youtube = youtube == Some(true);
        if youtube != self.youtube.is_some()
            || (youtube
                && matches!(
                    action,
                    Action::Suggest | Action::Find { .. } | Action::Download { .. }
                ))
        {
            return Err(INVALID);
        }
        let media = match (media, jellyfin, youtube) {
            (Some(path), None, false) if path.is_absolute() && path.is_file() => Some(path),
            (Some(_), None, false) => return Err(MEDIA),
            (None, Some(true), false) | (None, None, true) => None,
            _ => return Err(INVALID),
        };
        if self.stream.is_some() && media.is_some() {
            return Err(INVALID);
        }
        if matches!(action, Action::Save) {
            let preview = self.preview.as_ref().ok_or(PREVIEW_FIRST)?;
            if private
                && matches!(
                    preview.target,
                    PreviewTarget::Playback(_)
                        | PreviewTarget::CopyOf(_)
                        | PreviewTarget::OnlineSidecarFor(_)
                )
            {
                self.preview = None;
                return Err(PROTECTED);
            }
            if let (PreviewTarget::Playback(language), None) = (&preview.target, media.as_ref()) {
                let response = json!({"srt":preview.contents,"language":language});
                self.preview = None;
                return Ok(response);
            }
            if let (PreviewTarget::CopyOf(path), None) = (&preview.target, media.as_ref()) {
                let text = read_local(path)?;
                if std::str::from_utf8(&text)
                    .is_ok_and(|text| srt::without_reversed_cues(text) == preview.contents)
                {
                    // The menus name a file of the viewer by its own name.
                    let name = path.file_name().and_then(|name| name.to_str());
                    let response = json!({"srt":preview.contents,"language":"und","name":name});
                    self.preview = None;
                    return Ok(response);
                }
                return Err(CHANGED);
            }
            let path = preview.save(media.as_deref())?;
            self.preview = None;
            return Ok(json!({"path": path}));
        }
        self.preview = None;
        let preview = match (media, action) {
            (media, Action::Local { path, offset }) => {
                Preview::local(media, path, offset, private)?
            }
            (Some(media), Action::Suggest) => return Ok(json!({"title":suggestion(&media)})),
            (
                media,
                Action::Find {
                    title,
                    language,
                    use_movie_id,
                    key,
                },
            ) => {
                if private {
                    return Err(PROTECTED);
                }
                return self.find(media, &title, &language, use_movie_id, key.as_deref());
            }
            (media, Action::Download { id }) => {
                if private {
                    return Err(PROTECTED);
                }
                if self
                    .stream
                    .as_ref()
                    .is_some_and(|s| jellyfin::subtitles(s, None).is_none())
                {
                    self.releases.clear();
                    return Err("Playback changed. Reopen Get Subtitles.");
                }
                let release = self
                    .releases
                    .iter()
                    .find(|r| r.id == id && r.target == media)
                    .ok_or("Search again for the current movie.")?;
                let contents = match &release.provider {
                    Provider::Jellyfin(id) => jellyfin::subtitle_lookup::fetch(
                        self.stream.as_deref().ok_or(INVALID)?,
                        id,
                    )?,
                    Provider::External(id) => (self.providers.fetch)(id)?,
                };
                Preview {
                    target: media.map_or_else(
                        || PreviewTarget::Playback(release.language.clone()),
                        PreviewTarget::OnlineSidecarFor,
                    ),
                    contents,
                    scribe: false,
                }
            }
            (
                media,
                Action::Fetch {
                    server,
                    token,
                    reference,
                    offset,
                },
            ) => {
                let client = Scribe::new(media.as_deref(), private, &server, &token, trusted_ip)?;
                let id = transcript_id(&client.base, &reference)?;
                let bytes =
                    client.get(&format!("/transcripts/{id}/segments.json?include=words"))?;
                Preview {
                    target: media.map_or_else(
                        || PreviewTarget::Playback("und".into()),
                        PreviewTarget::OnlineSidecarFor,
                    ),
                    contents: convert(&bytes, Some(id), offset)?,
                    scribe: true,
                }
            }
            (
                media,
                Action::Prepare {
                    server,
                    token,
                    start,
                    end,
                    duration,
                    again,
                },
            ) => {
                let client = Scribe::new(media.as_deref(), private, &server, &token, trusted_ip)?;
                self.cancel.store(false, Ordering::Release);
                // It may be paid for already. The viewer sees it instead of a new question.
                if let Some(mut job) = self.known(&client.base)?.filter(|_| !again) {
                    if let Some(jobs) = &self.jobs {
                        if let Some(ip) = trusted_ip.filter(|ip| job.ip != Some(*ip)) {
                            jobs.reachable_at(&job, ip).map_err(|_| NOT_KEPT)?;
                            job.ip = trusted_ip;
                        } else if trusted_ip.is_none() && job.is_unfound() {
                            // With this token it may be found.
                            jobs.look_again(&job).map_err(|_| NOT_KEPT)?;
                            job = self.known(&client.base)?.ok_or(NOT_KEPT)?;
                        }
                    }
                    if let Some(doubt) = doubt(&job) {
                        return Ok(doubt);
                    }
                    return Ok(json!({
                        "known":job.job,
                        "ready":job.state == State::Ready,
                        "lasting":job.ip.is_some(),
                    }));
                }
                if youtube {
                    // The whole video is fetched once; there is no clip interval.
                    if !(1.0..=14_400.0).contains(&duration) {
                        return Err(LENGTH);
                    }
                    self.upload = Some(UploadPlan {
                        media: None,
                        origin: client.base.clone(),
                        ip: trusted_ip,
                        start: 0.0,
                        end: duration,
                        audio: None,
                        again,
                    });
                    return Ok(json!({"origin":client.base,"start":0.0,"end":duration}));
                }
                if media.is_none()
                    && !self
                        .stream
                        .as_deref()
                        .is_some_and(jellyfin::has_subtitle_audio)
                {
                    return Err(
                        "Open the main Jellyfin edition with download access to use Scribe.",
                    );
                }
                let (start, end) = interval(&start, &end, duration)?;
                self.upload = Some(UploadPlan {
                    media,
                    origin: client.base.clone(),
                    ip: trusted_ip,
                    start,
                    end,
                    audio: None,
                    again: false,
                });
                return Ok(json!({"origin":client.base,"start":start,"end":end}));
            }
            (None, Action::Extract) if youtube => {
                if private {
                    return Err(PROTECTED);
                }
                let mut plan = pending.filter(|p| p.audio.is_none()).ok_or(INVALID)?;
                let item = self.youtube.as_ref().ok_or(INVALID)?;
                if self.canceled() {
                    return Err(CANCELED);
                }
                let staging = tempfile::tempdir().map_err(|_| AUDIO_STAGING)?;
                let fetched = (item.audio)(&item.page, staging.path(), &self.cancel)?;
                if self.canceled() {
                    return Err(CANCELED);
                }
                plan.audio = Some(adopt_audio(&fetched, staging.path())?);
                self.upload = Some(plan);
                return Ok(json!({"ready":true}));
            }
            (None, Action::Extract) => {
                if private {
                    return Err(PROTECTED);
                }
                let mut plan = pending
                    .filter(|p| p.media.is_none() && p.audio.is_none())
                    .ok_or(INVALID)?;
                let stream = self.stream.as_deref().ok_or(INVALID)?;
                plan.audio = Some(jellyfin::subtitle_audio(stream, plan.start, plan.end)?);
                self.upload = Some(plan);
                return Ok(json!({"ready":true}));
            }
            (
                media,
                Action::Upload {
                    server,
                    token,
                    audio,
                },
            ) => {
                let client = Scribe::new(media.as_deref(), private, &server, &token, trusted_ip)?;
                const REVIEW: &str = "Review the audio and Scribe destination before sending.";
                let plan = pending
                    .filter(|p| p.media == media && p.origin == client.base && p.ip == trusted_ip)
                    .ok_or(REVIEW)?;
                let file = match (&media, &plan.audio) {
                    (Some(movie), None) if movie != &audio => audio.as_path(),
                    (None, Some(temp))
                        if audio.as_os_str().is_empty()
                            && (youtube
                                || self
                                    .stream
                                    .as_deref()
                                    .is_some_and(jellyfin::has_subtitle_audio)) =>
                    {
                        temp.as_ref()
                    }
                    _ => return Err(REVIEW),
                };
                let name = self
                    .youtube
                    .as_ref()
                    .map_or("audio", |item| item.upload_name.as_str());
                let known = self.known(&client.base)?;
                if !plan.again && known.is_some_and(|job| job.state != State::Failed) {
                    return Err(ALREADY_SENT);
                }
                let (Some(jobs), Some(item)) = (&self.jobs, &self.youtube) else {
                    let bytes = client
                        .upload(file, name, &self.cancel)
                        .map_err(Lost::reason)?;
                    return job_reply(&bytes, None);
                };
                // Written before the first byte leaves: a lost answer must not cost twice.
                let before = jobs
                    .sending(Upload {
                        video: &item.page,
                        server: &client.base,
                        title: item.title.as_deref(),
                        ip: trusted_ip,
                    })
                    .map_err(|_| NOT_KEPT)?;
                let answer = client
                    .upload(file, name, &self.cancel)
                    .and_then(|bytes| job_reply(&bytes, None).map_err(Lost::Unsure));
                let mut reply = match answer {
                    Ok(reply) => reply,
                    Err(Lost::No(reason)) => {
                        let _ = jobs.not_sent(&item.page, &client.base, before);
                        return Err(reason);
                    }
                    Err(Lost::Unsure(_)) => return Ok(json!({"error":UNSURE,"doubt":"unsure"})),
                };
                // The job exists either way. If it could not be kept, the viewer is told.
                let id = reply["job"].as_u64().unwrap_or_default();
                let kept = jobs.accepted(&item.page, &client.base, id);
                reply["remembered"] = kept.unwrap_or(false).into();
                reply["lasting"] = trusted_ip.is_some().into();
                return Ok(reply);
            }
            (media, Action::Job { server, token, id }) => {
                let client = Scribe::new(media.as_deref(), private, &server, &token, trusted_ip)?;
                if id == 0 {
                    return Err(INVALID);
                }
                return job_reply(&client.get(&format!("/jobs/{id}"))?, Some(id));
            }
            _ => return Err(INVALID),
        };
        let reply = preview.describe()?;
        self.preview = Some(preview);
        Ok(reply)
    }
}

/// What the viewer has to know before this video is sent once more, if there is anything. Every
/// shell shows the message and sends only when the viewer then asks for it.
fn doubt(job: &Job) -> Option<Value> {
    const AGAIN: &str = "Sending it again may cost money again.";
    let (doubt, what) = match (job.state, job.reason) {
        (State::Sending, _) => (
            "unsure",
            "An earlier upload ended without an answer, so Scribe may have this video. Check its queue.".to_owned(),
        ),
        (State::Waiting, _) if job.is_silent() => (
            "silent",
            format!(
                "Scribe got this video more than a week ago and has not finished job {}. Check its queue.",
                job.job
            ),
        ),
        (State::Waiting, _) if job.is_unfound() => (
            "missing",
            format!(
                "Scribe does not find job {} with this token. Enter the token that the video was sent with, or check its queue.",
                job.job
            ),
        ),
        (State::Failed, reason) => {
            ("failed", reason.unwrap_or(Reason::Failed).message("this video"))
        }
        (State::Waiting | State::Ready, _) => return None,
    };
    Some(json!({"doubt":doubt, "job":job.job, "message":format!("{what} {AGAIN}")}))
}

/// Ask Scribe about one remembered job, and keep its text when it is there. Blocking. The caller
/// has checked that no private session is on, and sets `stop` when one begins. A failed request
/// leaves the job as it is; an answer after which no text can come ends it.
pub fn follow(
    jobs: &ScribeJobs,
    job: &Job,
    token: &str,
    trusted_ip: Option<std::net::Ipv4Addr>,
    stop: &AtomicBool,
) -> Result<State> {
    const SAVE: &str = "Could not save the finished transcript on this computer.";
    let client = Scribe::new(None, false, &job.server, token, trusted_ip)?;
    let mut job = job.clone();
    let get = |path: String| match client.get(&path) {
        _ if stop.load(Ordering::Acquire) => Err(PROTECTED),
        answer => answer,
    };
    let reply = job_reply(&get(format!("/jobs/{}", job.job))?, Some(job.job))?;
    let text = match (reply["transcript"].as_u64(), reply["status"].as_str()) {
        (Some(id), _) => {
            job.transcript = Some(id);
            let bytes = get(format!("/transcripts/{id}/segments.json?include=words"))?;
            convert(&bytes, Some(id), 0.0).map_err(|reason| match reason {
                NO_CUES => Reason::Silent,
                _ => Reason::Timing,
            })
        }
        (None, Some("failed" | "done")) => Err(Reason::Failed),
        _ => {
            jobs.unfinished(&job).map_err(|_| SAVE)?;
            return Ok(State::Waiting);
        }
    };
    let text = text.as_deref().map_err(|reason| *reason);
    jobs.finished(&job, text).map_err(|_| SAVE)?;
    Ok(text.map_or(State::Failed, |_| State::Ready))
}

/// A way into a server: with a token, or from the network that it trusts, at this address.
type Way<'a> = (&'a str, Option<std::net::Ipv4Addr>);

/// Ask by one way after another until one gets an answer about the job. Another account, a wrong
/// token or a network that is away says nothing about the other way. Without an answer: what each
/// way said, and whether it was the trusted network.
fn by_any_way<'a>(
    ways: [Option<Way<'a>>; 2],
    mut ask: impl FnMut(Way<'a>) -> Result<State>,
) -> std::result::Result<State, Vec<(bool, &'static str)>> {
    let mut said = Vec::new();
    for way in ways.into_iter().flatten() {
        match ask(way) {
            Ok(state) => return Ok(state),
            Err(reason) => said.push((way.1.is_some(), reason)),
        }
    }
    Err(said)
}

/// What a shell asks about the remembered jobs of the player in `directory`. Blocking when it
/// follows them. A private session gets no answer, and one that begins meanwhile sets `stop`:
/// then nothing more is asked or written. Removing is always allowed.
pub fn jobs_request(directory: &Path, request: &[u8], stop: &AtomicBool) -> Value {
    #[derive(Deserialize)]
    #[serde(tag = "action", rename_all = "snake_case")]
    enum Ask {
        /// The job of one video, and the file with its text when it is there. At one server, or
        /// else the one to tell about.
        Of {
            video: String,
            server: Option<String>,
        },
        /// Remove what is known of one video, and its text.
        Forget { video: String },
        /// Remove the whole list and all texts.
        Clear,
        /// Ask Scribe about the jobs whose text is not here.
        Follow {
            /// Tokens that the viewer entered in this run, by server.
            #[serde(default)]
            tokens: std::collections::HashMap<String, String>,
            /// The server that lets this network in, and its address.
            trusted_server: Option<String>,
            trusted_ip: Option<std::net::Ipv4Addr>,
        },
    }
    #[derive(Deserialize)]
    struct Envelope {
        private: bool,
        #[serde(flatten)]
        ask: Ask,
    }
    let Ok(Envelope { private, ask }) = serde_json::from_slice(request) else {
        return json!({"error":INVALID});
    };
    let jobs = ScribeJobs::new(directory);
    let page = |video: &str| YoutubeVideo::from_page(video, None, None).map(|v| v.page_url);
    let removed = |done: io::Result<()>| match done {
        Ok(()) => json!({}),
        Err(_) => json!({"error":"Could not remove the transcripts on this computer."}),
    };
    match ask {
        Ask::Forget { video } => {
            page(&video).map_or(json!({"error":INVALID}), |page| removed(jobs.forget(&page)))
        }
        Ask::Clear => removed(jobs.clear()),
        _ if private => json!({"error":PROTECTED}),
        Ask::Of { video, server } => {
            let page = page(&video);
            let job = page.and_then(|page| match server {
                Some(server) => jobs.at(&page, &https_origin(&server).ok()?.0),
                None => jobs.of(&page),
            });
            let Some(job) = job else {
                return json!({});
            };
            let mut reply = json!({
                "job":job.job, "state":job.state, "path":jobs.text_of(&job), "transcript":job.transcript,
            });
            // In the same words as before another sending. The player goes on asking about a job that
            // is still there; one on its way has no answer yet.
            if let Some(doubt) = doubt(&job).filter(|_| job.state != State::Sending) {
                reply["doubt"] = doubt["doubt"].clone();
                reply["message"] = doubt["message"].clone();
            }
            reply
        }
        Ask::Follow {
            tokens,
            trusted_server,
            trusted_ip,
        } => {
            // As the jobs name it: a shell may hold the address as it was typed.
            let name = |server: &str| {
                https_origin(server).map_or(String::new(), |(base, _)| base.to_ascii_lowercase())
            };
            let tokens: std::collections::HashMap<_, _> = tokens
                .iter()
                .map(|(server, token)| (name(server), token.as_str()))
                .collect();
            let trusted = trusted_server.as_deref().map(name);
            let mut ended = Vec::new();
            // What did not work with a server in this round, by the way in: with a token or not.
            let mut failed = std::collections::HashMap::<(String, bool), &'static str>::new();
            let mut denied = std::collections::BTreeMap::<String, &'static str>::new();
            for job in jobs.due() {
                let server = name(&job.server);
                let token = tokens.get(&server).map(|token| (*token, None));
                let here = trusted_ip.filter(|_| trusted.as_ref() == Some(&server));
                let network = here.or(job.ip).map(|ip| ("", Some(ip)));
                // The way it was sent comes first. Without any the job stays as it is.
                let ways = if job.trusted {
                    [network, token]
                } else {
                    [token, network]
                };
                let answer = by_any_way(ways, |(token, ip)| {
                    if stop.load(Ordering::Acquire) {
                        return Err(PROTECTED);
                    }
                    let way = (server.clone(), ip.is_none());
                    if let Some(reason) = failed.get(&way) {
                        return Err(*reason);
                    }
                    let answer = follow(&jobs, &job, token, ip, stop);
                    // The others at this server need not wait for the same answer.
                    if let Err(reason @ (DENIED | LAN_DENIED | UNREACHABLE | LAN_UNREACHABLE)) =
                        answer
                    {
                        failed.insert(way, reason);
                    }
                    answer
                });
                if stop.load(Ordering::Acquire) {
                    return json!({"error":PROTECTED});
                }
                let reason = match answer {
                    Ok(State::Failed) => {
                        let now = jobs.at(&job.video, &job.server);
                        now.and_then(|job| job.reason).unwrap_or(Reason::Failed)
                    }
                    Ok(_) => continue,
                    Err(said) => {
                        let refusal = |(_, reason): &&(bool, &'static str)| {
                            matches!(*reason, DENIED | LAN_DENIED)
                        };
                        if let Some((_, reason)) = said.iter().rfind(refusal) {
                            denied.insert(server, *reason);
                        }
                        // Only the way it was sent can tell that the job is gone.
                        if !said.contains(&(job.trusted, MISSING))
                            || !jobs.missing(&job).unwrap_or(false)
                            || jobs.finished(&job, Err(Reason::Gone)).is_err()
                        {
                            continue;
                        }
                        Reason::Gone
                    }
                };
                ended.push(json!({
                    "video":job.video,
                    "job":job.job,
                    "message":reason.message(&job.name()),
                }));
            }
            let mut reply = json!({"waiting":jobs.waiting().len()});
            if !ended.is_empty() {
                reply["ended"] = ended.into();
            }
            if !denied.is_empty() {
                // The viewer has to do something: another token, or another network.
                reply["denied"] = denied
                    .into_iter()
                    .map(|(server, message)| json!({"server":server,"message":message}))
                    .collect();
            }
            reply
        }
    }
}

fn interval(start: &str, end: &str, duration: f64) -> Result<(f64, f64)> {
    const MESSAGE: &str = "Choose a range within the movie, from one second to four hours.";
    let start = time_code::parse(Some(start)).ok_or(MESSAGE)?;
    let end = time_code::parse(Some(end)).ok_or(MESSAGE)?;
    if !duration.is_finite() || end > duration || !(1.0..=14_400.0).contains(&(end - start)) {
        return Err(MESSAGE);
    }
    Ok((start, end))
}

fn read_local(path: &Path) -> Result<Vec<u8>> {
    const FAILED: &str = "Could not read the selected subtitle file.";
    if !path.is_absolute() || !path.is_file() {
        return Err(FAILED);
    }
    bounded(File::open(path).map_err(|_| FAILED)?, FAILED)
}

fn bounded(reader: impl Read, failed: &'static str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| failed)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(TOO_LARGE);
    }
    Ok(bytes)
}

fn suggestion(media: &Path) -> String {
    if let Some(meta) = nfo_metadata::read_sidecar(media) {
        return match meta.year {
            Some(year) => format!("{} {year}", meta.title),
            None => meta.title,
        };
    }
    let stem = media
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .replace(['.', '_'], " ");
    let mut words = Vec::new();
    for word in stem.split_whitespace() {
        if matches!(
            word.to_ascii_lowercase().as_str(),
            "480p"
                | "720p"
                | "1080p"
                | "2160p"
                | "4k"
                | "web-dl"
                | "bluray"
                | "webrip"
                | "x264"
                | "x265"
        ) {
            break;
        }
        words.push(word);
    }
    words.join(" ")
}

#[derive(Deserialize)]
struct Transcript {
    transcript_id: u64,
    segments: Vec<Segment>,
}

#[derive(Deserialize)]
struct Segment {
    start: f64,
    end: f64,
    text: String,
    speaker: Option<String>,
    /// Missing from older transcripts and from providers without word times.
    #[serde(default)]
    words: Option<Vec<SpokenWord>>,
}

#[derive(Deserialize)]
struct SpokenWord {
    start: Option<f64>,
    end: Option<f64>,
    text: String,
    #[serde(rename = "type")]
    kind: Option<String>,
}

impl Segment {
    // Scribe restarts the chunk counter independently of the speaker number.
    fn speaker_id(&self) -> Option<&str> {
        let name = self.speaker.as_deref()?;
        if let Some((chunk, speaker)) = name.strip_prefix('c').and_then(|s| s.split_once('_'))
            && !chunk.is_empty()
            && chunk.bytes().all(|b| b.is_ascii_digit())
            && speaker.starts_with("speaker_")
        {
            return Some(speaker);
        }
        Some(name)
    }

    /// Paragraph text without `audio_event` annotations.
    fn speech_text(&self) -> String {
        let Some(words) = &self.words else {
            return plain(&self.text);
        };
        let mut rest = self.text.as_str();
        let words_only = rest.trim().is_empty();
        let mut kept = String::with_capacity(self.text.len());
        for word in words {
            let token = word.text.trim();
            if token.is_empty() {
                continue;
            }
            let is_event = word.kind.as_deref() == Some("audio_event");
            if words_only {
                if is_event {
                    continue;
                }
                let join = kept.ends_with(is_cjk) && token.starts_with(is_cjk);
                if !kept.is_empty() && !join {
                    kept.push(' ');
                }
                kept.push_str(token);
            } else if let Some(at) = rest.find(token) {
                if is_event {
                    kept.push_str(&rest[..at]);
                } else {
                    kept.push_str(&rest[..at + token.len()]);
                }
                rest = &rest[at + token.len()..];
            } else if is_event && let Some(at) = kept.find(token) {
                kept.replace_range(at..at + token.len(), " ");
            }
        }
        kept.push_str(rest);
        plain(&kept)
    }

    /// Map source slots to byte ranges in the normalized paragraph. Unmapped
    /// source words disappear, while gaps in the paragraph remain untimed.
    fn edited_ranges(
        source: &[SpokenWord],
        speech: &str,
    ) -> Option<Vec<Option<std::ops::Range<usize>>>> {
        let original: Vec<_> = source
            .iter()
            .enumerate()
            .filter(|(_, w)| w.kind.as_deref() != Some("audio_event"))
            .map(|(i, w)| (i, w.text.trim()))
            .filter(|(_, text)| !text.is_empty())
            .collect();
        // plain() separates tokens with exactly one ASCII space.
        let mut offset = 0;
        let tokens: Vec<_> = speech
            .split_whitespace()
            .map(|token| {
                let start = offset;
                offset += token.len() + 1;
                (token, start..start + token.len())
            })
            .collect();
        if original.is_empty()
            || tokens.is_empty()
            || original
                .iter()
                .any(|(_, t)| t.contains(char::is_whitespace))
        {
            return None;
        }

        // Limit the quadratic work to the edited span, even in long paragraphs.
        let mut ranges = vec![None; source.len()];
        let mut left = 0;
        let (mut right, mut tail) = (original.len(), tokens.len());
        let longest = right.max(tail);
        while left < right.min(tail) && original[left].1 == tokens[left].0 {
            ranges[original[left].0] = Some(tokens[left].1.clone());
            left += 1;
        }
        while left < right.min(tail) && original[right - 1].1 == tokens[tail - 1].0 {
            right -= 1;
            tail -= 1;
            ranges[original[right].0] = Some(tokens[tail].1.clone());
        }
        let matched = left + original.len() - right;
        let original = &original[left..right];
        let tokens = &tokens[left..tail];
        let (n, m) = (original.len(), tokens.len());
        if n == 0 || m == 0 {
            return (matched * 2 >= longest).then_some(ranges);
        }
        let width = m + 1;
        let cells = (n + 1).checked_mul(width)?;
        if cells > 1_000_000 {
            return None;
        }
        let mut lengths = vec![0usize; cells];
        for (i, &(_, word)) in original.iter().enumerate() {
            for (j, (token, _)) in tokens.iter().enumerate() {
                let k = i * width + j;
                lengths[k + width + 1] = if word == *token {
                    lengths[k] + 1
                } else {
                    lengths[k + 1].max(lengths[k + width])
                };
            }
        }
        // A few coincidental matches cannot anchor a rewritten paragraph.
        if (matched + lengths[cells - 1]) * 2 < longest {
            return None;
        }

        let (mut i, mut j) = (n, m);
        while i > 0 && j > 0 {
            let k = i * width + j;
            let (index, word) = original[i - 1];
            let (token, range) = &tokens[j - 1];
            // Prefer a substitution when it preserves all remaining matches.
            if word == *token || lengths[k] == lengths[k - width - 1] {
                ranges[index] = Some(range.clone());
                i -= 1;
            } else if lengths[k] == lengths[k - width] {
                i -= 1;
                continue;
            }
            j -= 1;
        }
        Some(ranges)
    }

    /// Align against speech only. Some providers leave untimed words out of
    /// the list, and an event may be absent from the paragraph altogether.
    fn timed_words(&self, speech: &str, offset: f64, prev_char: Option<char>) -> Vec<TimedWord> {
        let Some(source) = self.words.as_ref().filter(|words| !words.is_empty()) else {
            return Vec::new();
        };
        let edits = Self::edited_ranges(source, speech);
        let mut rest = speech;
        let mut words = Vec::new();
        let speaker = self.speaker_id().map(str::to_owned);
        let fill = |words: &mut Vec<TimedWord>, gap: &str| {
            for (i, part) in gap.split(' ').enumerate() {
                if !part.is_empty() {
                    words.push(TimedWord {
                        text: part.to_owned(),
                        space_before: i != 0,
                        speaker: speaker.clone(),
                        ..TimedWord::default()
                    });
                }
            }
        };
        for (index, word) in source.iter().enumerate() {
            if word.kind.as_deref() == Some("audio_event") {
                words.push(TimedWord {
                    kind: TokenKind::Event,
                    ..TimedWord::default()
                });
                continue;
            }
            let (text, gap, tail) = if let Some(ranges) = &edits {
                let Some(range) = &ranges[index] else {
                    continue;
                };
                let consumed = speech.len() - rest.len();
                (
                    speech[range.clone()].to_owned(),
                    &speech[consumed..range.start],
                    &speech[range.end..],
                )
            } else {
                let text = plain(&word.text);
                if text.is_empty() {
                    continue;
                }
                let Some((gap, tail)) = rest.split_once(&text) else {
                    return Vec::new();
                };
                (text, gap, tail)
            };
            fill(&mut words, gap);
            words.push(TimedWord {
                text,
                space_before: gap.ends_with(' '),
                time: word
                    .start
                    .zip(word.end)
                    .map(|(start, end)| (start + offset, end + offset)),
                speaker: speaker.clone(),
                kind: TokenKind::Word,
            });
            rest = tail;
        }
        fill(&mut words, rest);
        if let Some(first) = words.iter_mut().find(|w| w.kind == TokenKind::Word) {
            first.space_before = self.text.starts_with(char::is_whitespace)
                || !(prev_char.is_some_and(is_cjk) && first.text.starts_with(is_cjk));
        }
        words
    }

    /// The whole paragraph as one cue, for a transcript without word times. A
    /// sentence break does not tell us when the next word was spoken.
    fn paragraph(&self, offset: f64, text: String) -> Option<cue_lines::Cue> {
        let speaker = plain(self.speaker.as_deref().unwrap_or_default());
        (!text.is_empty()).then(|| cue_lines::Cue {
            start: self.start + offset,
            end: self.end + offset,
            text: if speaker.is_empty() {
                text
            } else {
                format!("{speaker}: {text}")
            },
        })
    }
}

fn is_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{2E80}'..='\u{2EFF}'
            | '\u{2F00}'..='\u{2FDF}'
            | '\u{3001}'..='\u{303F}'
            | '\u{3040}'..='\u{309F}'
            | '\u{30A0}'..='\u{30FF}'
            | '\u{3100}'..='\u{312F}'
            | '\u{31A0}'..='\u{31BF}'
            | '\u{31C0}'..='\u{31EF}'
            | '\u{31F0}'..='\u{31FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FE30}'..='\u{FE4F}'
            | '\u{FF01}'..='\u{FF0F}'
            | '\u{FF1A}'..='\u{FF20}'
            | '\u{FF3B}'..='\u{FF40}'
            | '\u{FF5B}'..='\u{FF65}'
            | '\u{20000}'..='\u{2FA1F}'
            | '\u{30000}'..='\u{323AF}'
    )
}

/// Short cues where the words have times, whole paragraphs where they do not.
fn cues(segments: &[Segment], offset: f64) -> Result<Vec<cue_lines::Cue>> {
    let mut cues = Vec::new();
    let mut run = Vec::new();
    let flush = |run: &mut Vec<TimedWord>, cues: &mut Vec<cue_lines::Cue>| -> Result<()> {
        cues.extend(cue_lines::cut(run).map_err(|_| TIMING)?);
        run.clear();
        Ok(())
    };
    let mut last_start = None;
    let mut last_char = None;
    for segment in segments {
        let speech_text = segment.speech_text();
        let words = segment.timed_words(&speech_text, offset, last_char);
        let mut speech = 0;
        let mut timed = 0;
        let mut previous = last_start;
        let mut ordered = true;
        for word in &words {
            if word.kind == TokenKind::Event {
                continue;
            }
            let spoken = word.text.chars().any(char::is_alphanumeric);
            speech += usize::from(spoken);
            if let Some((start, end)) = word.time {
                ordered &= start >= previous.unwrap_or(offset)
                    && end >= start
                    && end.max(start + 1.0) < 359_999.999_5;
                previous = Some(start);
                timed += usize::from(spoken);
            }
        }
        if speech_text.is_empty() && words.iter().any(|w| w.kind == TokenKind::Event) {
            continue;
        }
        // Punctuation alone neither supplies nor needs a speech anchor.
        if ordered && timed > 0 && timed * 2 >= speech {
            run.extend(words);
            last_start = previous;
            last_char = speech_text.chars().last();
        } else {
            flush(&mut run, &mut cues)?;
            cues.extend(segment.paragraph(offset, speech_text));
            last_start = None;
            last_char = None;
        }
    }
    flush(&mut run, &mut cues)?;
    Ok(cues)
}

fn stamp(seconds: f64) -> String {
    let ms = (seconds * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn convert(bytes: &[u8], expected: Option<u64>, offset: f64) -> Result<String> {
    use std::fmt::Write;
    let transcript: Transcript =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
            .map_err(|_| TIMING)?;
    if transcript.transcript_id == 0
        || expected.is_some_and(|id| id != transcript.transcript_id)
        || !offset.is_finite()
        || offset < 0.0
    {
        return Err(TIMING);
    }
    let mut previous = 0.0;
    for segment in &transcript.segments {
        let start = segment.start + offset;
        let end = segment.end + offset;
        if segment.start < 0.0
            || start < previous
            || end >= 359_999.999_5
            || (end * 1000.0).round() <= (start * 1000.0).round()
        {
            return Err("Scribe returned invalid or unordered timestamps.");
        }
        previous = start;
    }
    let mut output = String::new();
    let mut count = 0;
    for cue in cues(&transcript.segments, offset)? {
        count += 1;
        let _ = writeln!(
            output,
            "{count}\n{} --> {}\n{}\n",
            stamp(cue.start),
            stamp(cue.end),
            cue.text
        );
        if output.len() as u64 > MAX_BYTES {
            return Err(TOO_LARGE);
        }
    }
    if count == 0 {
        return Err(NO_CUES);
    }
    Ok(output)
}

// Flatten embedded cue separators and neutralize markup in service-supplied plain text.
fn plain(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('<', "‹")
        .replace('>', "›")
        .replace('{', "｛")
        .replace('}', "｝")
}

impl Preview {
    fn local(media: Option<PathBuf>, path: PathBuf, offset: f64, private: bool) -> Result<Self> {
        let extension = path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        match (extension.as_deref(), media) {
            (Some("srt"), movie) => {
                let text = String::from_utf8(read_local(&path)?)
                    .map_err(|_| "Choose an SRT file encoded as UTF-8.")?;
                let contents = srt::without_reversed_cues(&text).into_owned();
                let (contents, target) = match movie {
                    Some(movie) => (contents, PreviewTarget::SidecarFor(movie)),
                    // The viewer's own file is played as it is, or as a copy without such cues.
                    // A private session makes no copies.
                    None if private || contents == text => (text, PreviewTarget::ExistingSrt(path)),
                    None => (contents, PreviewTarget::CopyOf(path)),
                };
                Ok(Self {
                    contents,
                    target,
                    scribe: false,
                })
            }
            (Some("json"), Some(movie)) => Ok(Self {
                contents: convert(&read_local(&path)?, None, offset)?,
                target: PreviewTarget::SidecarFor(movie),
                scribe: true,
            }),
            (_, None) => Err("Choose a UTF-8 SRT file for Jellyfin playback."),
            _ => Err("Choose a Scribe JSON export or an SRT file."),
        }
    }

    fn describe(&self) -> Result<Value> {
        if self.contents.contains('\0') || self.contents.lines().any(|line| line.len() > 32_768) {
            return Err("Choose an uncompressed UTF-8 subtitle file with normal line lengths.");
        }
        let mut cues = srt::parse(Some(&self.contents));
        cues.retain(srt::SrtCue::has_time);
        if cues.is_empty() {
            return Err(NO_CUES);
        }
        let rows: Vec<_> = cues
            .iter()
            .take(5)
            .map(|cue| {
                json!({
                    "time": time_code::format_clock(cue.start_seconds),
                    "text":cue.text.chars().take(300).collect::<String>(),
                })
            })
            .collect();
        Ok(json!({
            "count":cues.len(), "rows":rows, "scribe":self.scribe,
            "paragraphs":self.scribe && cues.iter().any(|cue| cue.end_seconds - cue.start_seconds > 10.0 || cue.text.chars().count() > 120),
        }))
    }

    fn save(&self, media: Option<&Path>) -> Result<PathBuf> {
        let movie = match (&self.target, media) {
            (PreviewTarget::ExistingSrt(path), None) => {
                if read_local(path)? != self.contents.as_bytes() {
                    return Err(CHANGED);
                }
                return Ok(path.clone());
            }
            (
                PreviewTarget::SidecarFor(movie) | PreviewTarget::OnlineSidecarFor(movie),
                Some(current),
            ) if movie == current => movie,
            _ => return Err(PREVIEW_FIRST),
        };
        let path = if self.scribe {
            scribe_subtitles::generated_srt_sidecar_path(movie).ok_or(MEDIA)?
        } else {
            movie.with_extension("srt")
        };
        let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or(MEDIA)?)
            .map_err(|_| SAVE_FAILED)?;
        file.write_all(self.contents.as_bytes())
            .map_err(|_| SAVE_FAILED)?;
        file.as_file().sync_all().map_err(|_| SAVE_FAILED)?;
        // Test and claim the name in one operation, including when it is a symlink.
        for n in 1..=100 {
            let candidate = if n == 1 {
                path.clone()
            } else {
                path.with_extension(format!("{n}.srt"))
            };
            match file.persist_noclobber(&candidate) {
                Ok(_) => return Ok(candidate),
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    file = error.file
                }
                Err(_) => return Err(SAVE_FAILED),
            }
        }
        Err("Too many subtitle copies already exist beside this movie.")
    }
}

/// Interpret a link only as an ID on the explicitly configured origin. Never
/// fetch a pasted URL, follow a share link, or send a bearer token to a redirect.
fn transcript_id(base: &str, reference: &str) -> Result<u64> {
    let reference = reference.trim().trim_end_matches('/');
    let id = if let Some(path) = reference.strip_prefix(base) {
        path.strip_prefix("/#/transcript/")
            .or_else(|| path.strip_prefix("/transcripts/"))
            .map(|value| value.strip_suffix("/segments.json").unwrap_or(value))
            .unwrap_or_default()
    } else {
        reference
    };
    id.parse()
        .ok()
        .filter(|value: &u64| *value > 0 && id.bytes().all(|byte| byte.is_ascii_digit()))
        .ok_or("Enter a transcript ID or a transcript link from this Scribe server.")
}

/// An upload that brought no job.
#[derive(Debug, PartialEq, Eq)]
enum Lost {
    /// Scribe did not get the whole sound, or refused it.
    No(&'static str),
    /// It may have it.
    Unsure(&'static str),
}

impl Lost {
    fn reason(self) -> &'static str {
        let (Self::No(reason) | Self::Unsure(reason)) = self;
        reason
    }
}

struct Scribe {
    base: String,
    auth: Option<HeaderValue>,
    lan: Option<crate::jellyfin::lan::LanResolver>,
}

/// What a server says before anything is sent to it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServerAnswer {
    /// The private network is enough.
    Trusted,
    /// Something answers there and lets nobody in without a token.
    WantsToken,
}

/// Ask who the user is on `server`. The request carries no token, so an address that is
/// still being typed learns nothing. Blocking, and independent of any window.
pub fn ask_server(server: &str, trusted_ip: Option<std::net::Ipv4Addr>) -> Result<ServerAnswer> {
    let (base, uri) = https_origin(server)?;
    let lan = match trusted_ip {
        Some(ip) => {
            Some(crate::jellyfin::lan::LanResolver::pinned(&uri, ip).ok_or(PRIVATE_ADDRESS)?)
        }
        None => None,
    };
    let trusted = lan.is_some();
    let client = Scribe {
        base,
        auth: None,
        lan,
    };
    // A pinned agent has already verified that the server trusts this network.
    let agent = client.agent(8)?;
    if trusted {
        return Ok(ServerAnswer::Trusted);
    }
    let reply = agent
        .get(format!("{}/api/auth/me", client.base))
        .header("Accept", "application/json")
        .call()
        .map_err(|_| UNREACHABLE)?;
    match reply.status().as_u16() {
        401 | 403 => Ok(ServerAnswer::WantsToken),
        _ => Err(BAD_REPLY),
    }
}

fn https_origin(server: &str) -> Result<(String, Uri)> {
    let base = server.trim().trim_end_matches('/');
    let uri = base.parse::<Uri>().map_err(|_| SERVER)?;
    let authority = uri.authority().ok_or(SERVER)?;
    let host = authority.host();
    if (uri.scheme_str() != Some("https") && !plain_http_for_tests())
        || host.is_empty()
        || base.contains(['\\', '@', '?', '#', '%'])
        || uri.path() != "/"
        || (authority.as_str() != host && authority.port_u16().is_none_or(|port| port == 0))
    {
        return Err(SERVER);
    }
    Ok((base.to_owned(), uri))
}

impl Scribe {
    fn new(
        media: Option<&Path>,
        private: bool,
        server: &str,
        token: &str,
        trusted_ip: Option<std::net::Ipv4Addr>,
    ) -> Result<Self> {
        if private {
            return Err(PROTECTED);
        }
        let (base, uri) = https_origin(server)?;
        // Only local files have a sidecar destination. A Direct Play stream
        // never enters the sidecar state machine or the Scribe request.
        let base = if let Some(media) = media {
            let mut state = ScribeSubtitleState::new(ScribeSubtitleConfig::supported(&base));
            state
                .begin(ScribeSubtitleContext {
                    private_session: private,
                    request: ScribeSubtitleRequest::for_media_path(media),
                })
                .map_err(|error| error.message())?;
            state.network_endpoint(private).ok_or(PROTECTED)?.to_owned()
        } else {
            base
        };
        let token = token.trim();
        if let Some(ip) = trusted_ip {
            if !token.is_empty() {
                return Err("Choose either trusted network access or a Scribe token.");
            }
            let lan = crate::jellyfin::lan::LanResolver::pinned(&uri, ip).ok_or(PRIVATE_ADDRESS)?;
            return Ok(Self {
                base,
                auth: None,
                lan: Some(lan),
            });
        }
        const TOKEN: &str = "Enter a Scribe access token for this server.";
        if token.is_empty() || token.len() > 16_384 || !token.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(TOKEN);
        }
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| TOKEN)?;
        auth.set_sensitive(true);
        Ok(Self {
            base,
            auth: Some(auth),
            lan: None,
        })
    }

    // Preparation is offline. Check network trust immediately before each
    // operation, including after audio extraction, using the very same agent.
    fn agent(&self, timeout: u64) -> Result<ureq::Agent> {
        let config = ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(timeout)))
            .timeout_connect(Some(Duration::from_secs(8)));
        let config = if plain_http_for_tests() {
            config.proxy(None)
        } else {
            config
        };
        let Some(lan) = &self.lan else {
            return Ok(ureq::Agent::new_with_config(config.build()));
        };
        // A proxy would resolve the hostname itself and could pick a public
        // route. This agent is exclusively for the configured private socket.
        let agent = ureq::Agent::with_parts(
            config.proxy(None).build(),
            ureq::unversioned::transport::DefaultConnector::default(),
            lan.clone(),
        );
        let response = agent
            .get(format!("{}/api/auth/me", self.base))
            .header("Accept", "application/json")
            .config()
            .timeout_global(Some(Duration::from_secs(8)))
            .build()
            .call()
            .map_err(|_| LAN_UNREACHABLE)?;
        verify_lan_identity(response)?;
        Ok(agent)
    }

    fn get(&self, path: &str) -> Result<Vec<u8>> {
        let mut request = self
            .agent(25)?
            .get(format!("{}{path}", self.base))
            .header("Accept", "application/json");
        if let Some(auth) = &self.auth {
            request = request.header("Authorization", auth.clone());
        }
        Self::read(request.call())
    }

    fn upload(
        &self,
        audio: &Path,
        name: &str,
        cancel: &AtomicBool,
    ) -> std::result::Result<Vec<u8>, Lost> {
        const AUDIO: &str = "Could not read the extracted audio. Select a shorter interval.";
        if !audio.is_absolute() || !audio.is_file() || sound_type(audio).is_none() {
            return Err(Lost::No(AUDIO));
        }
        let (extension, mime) = sound_type(audio).ok_or(Lost::No(AUDIO))?;
        let file = File::open(audio).map_err(|_| Lost::No(AUDIO))?;
        let length = file.metadata().map_err(|_| Lost::No(AUDIO))?.len();
        if !(1..=256 * 1024 * 1024).contains(&length) {
            return Err(Lost::No(AUDIO));
        }
        let boundary = format!("okp-{}", uuid::Uuid::new_v4().simple());
        let (head, tail) = multipart(&boundary, &format!("{name}.{extension}"), mime);
        let total = length + (head.len() + tail.len()) as u64;
        let mut body = Cancelable {
            inner: io::Cursor::new(head)
                .chain(file.take(length))
                .chain(io::Cursor::new(tail)),
            cancel,
            left: total,
        };
        if cancel.load(Ordering::Acquire) {
            return Err(Lost::No(CANCELED));
        }
        let mut request = self
            .agent(300)
            .map_err(Lost::No)?
            .post(format!("{}/jobs/upload", self.base))
            .header("Accept", "application/json")
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .header("Content-Length", total.to_string());
        if let Some(auth) = &self.auth {
            request = request.header("Authorization", auth.clone());
        }
        let reply = request.send(ureq::SendBody::from_reader(&mut body));
        // A stopped body never completes the upload, so Scribe creates no job. A Cancel that
        // came after the whole body is too late: the job exists and must not be lost.
        let status = reply.as_ref().map_or(0, |reply| reply.status().as_u16());
        let accepted = matches!(status, 200 | 201);
        // A server that fails after the whole body may have stored it first.
        let refused = matches!(status, 300..=499);
        let unsure = body.left == 0 && !refused;
        if cancel.load(Ordering::Acquire) && !accepted {
            return Err(if unsure {
                Lost::Unsure(CANCELED)
            } else {
                Lost::No(CANCELED)
            });
        }
        Self::read(reply).map_err(if unsure { Lost::Unsure } else { Lost::No })
    }

    fn read(
        reply: std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<Vec<u8>> {
        let reply = reply.map_err(|_| UNREACHABLE)?;
        match reply.status().as_u16() {
            200 | 201 => bounded(reply.into_body().into_reader(), BAD_REPLY),
            300..=399 => Err("Use the final Scribe server address. Redirects are disabled."),
            401 | 403 => Err(DENIED),
            404 => Err(MISSING),
            413 => Err("The audio exceeded the Scribe upload limit. Choose a shorter interval."),
            422 => Err("Scribe could not process this request."),
            429 => Err("Scribe request limit reached. Try again later."),
            503 => Err("Scribe is unavailable or audio storage is disabled."),
            _ => Err(BAD_REPLY),
        }
    }
}

#[cfg(test)]
thread_local! {
    static PLAIN_HTTP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Tests talk to a loopback fake server without TLS. Release builds never do.
fn plain_http_for_tests() -> bool {
    #[cfg(test)]
    {
        PLAIN_HTTP.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        false
    }
}

fn verify_lan_identity(response: ureq::http::Response<ureq::Body>) -> Result<()> {
    #[derive(Deserialize)]
    struct Identity {
        authenticated: bool,
        kind: String,
    }
    const DENIED: &str = LAN_DENIED;
    if response.status() != 200 {
        return Err(DENIED);
    }
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(16_385)
        .read_to_end(&mut bytes)
        .map_err(|_| DENIED)?;
    if bytes.len() <= 16_384
        && serde_json::from_slice::<Identity>(&bytes)
            .is_ok_and(|me| me.authenticated && me.kind == "trusted-lan")
    {
        Ok(())
    } else {
        Err(DENIED)
    }
}

/// Stops the upload body at the next read once Cancel is set.
struct Cancelable<'a, R> {
    inner: R,
    cancel: &'a AtomicBool,
    /// Bytes that have not been handed over yet.
    left: u64,
}

impl<R: Read> Read for Cancelable<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::Error::other(CANCELED));
        }
        let read = self.inner.read(buf)?;
        self.left = self.left.saturating_sub(read as u64);
        Ok(read)
    }
}

/// The containers that a sound comes in, by the name of its file.
fn sound_type(path: &Path) -> Option<(&'static str, &'static str)> {
    match path.extension()?.to_str()? {
        "m4a" => Some(("m4a", "audio/mp4")),
        "webm" => Some(("webm", "audio/webm")),
        _ => None,
    }
}

/// The public video title as an upload file name without its ending: no quotes, separators or
/// control characters, at most 120 characters. Anything that is not a public
/// title stays anonymous.
fn upload_name(title: &str) -> String {
    if !is_video_title(title) {
        return "audio".to_owned();
    }
    let kept: String = title
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '"' | '\\' | '/' | ':' | ';') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let name: String = kept
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(120)
        .collect();
    let name = name.trim_end_matches(['.', ' ']);
    if name.is_empty() {
        "audio".to_owned()
    } else {
        name.to_owned()
    }
}

/// Move the fetched sound out of its staging directory into a private
/// temporary file that is removed when the plan ends.
fn adopt_audio(fetched: &Path, staging: &Path) -> Result<tempfile::TempPath> {
    let staging = staging.canonicalize().map_err(|_| AUDIO_STAGING)?;
    let fetched = fetched.canonicalize().map_err(|_| AUDIO_STAGING)?;
    if fetched.parent() != Some(staging.as_path()) || !fetched.is_file() {
        return Err(AUDIO_STAGING);
    }
    let (extension, _) = sound_type(&fetched).ok_or(AUDIO_STAGING)?;
    let target = tempfile::Builder::new()
        .prefix("okp-transcription-")
        .suffix(&format!(".{extension}"))
        .tempfile()
        .map_err(|_| AUDIO_STAGING)?
        .into_temp_path();
    if std::fs::rename(&fetched, &target).is_err() {
        std::fs::copy(&fetched, &target).map_err(|_| AUDIO_STAGING)?;
    }
    Ok(target)
}

fn multipart(boundary: &str, name: &str, mime: &str) -> (String, String) {
    let mut head = String::new();
    for field in ["summarize", "notify"] {
        head.push_str(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\nfalse\r\n"
        ));
    }
    head.push_str(&format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: {mime}\r\n\r\n"));
    (head, format!("\r\n--{boundary}--\r\n"))
}

fn job_reply(bytes: &[u8], expected: Option<u64>) -> Result<Value> {
    #[derive(Deserialize)]
    struct Brief {
        id: u64,
    }
    #[derive(Deserialize)]
    struct Job {
        job_id: u64,
        status: String,
        transcript: Option<Brief>,
    }
    let job: Job = serde_json::from_slice(bytes).map_err(|_| BAD_REPLY)?;
    if job.job_id == 0
        || expected.is_some_and(|id| id != job.job_id)
        || !matches!(
            job.status.as_str(),
            "queued"
                | "downloading"
                | "transcribing"
                | "summarizing"
                | "archiving"
                | "done"
                | "failed"
        )
    {
        return Err(BAD_REPLY);
    }
    // GET /jobs may include a previous transcript for the same content
    // while the new upload is still queued or being transcribed.
    let transcript = job
        .transcript
        .filter(|_| matches!(job.status.as_str(), "archiving" | "done"))
        .map(|t| t.id)
        .filter(|id| *id > 0);
    Ok(json!({"job":job.job_id, "status":job.status, "transcript":transcript}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const EXPORT: &str = r#"{
        "transcript_id": 41, "transcribe_provider": null, "speaker_count": 1,
        "segments": [
            {"start":0.01,"end":1.8,"text":"Hello\n\nworld","speaker":"A"},
            {"start":2.0,"end":24.425,"text":"שלום 123","speaker":null}
        ]
    }"#;

    fn movie() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let media = root.path().join("Film.S02E04.1080p.mp4");
        fs::write(&media, []).unwrap();
        (root, media)
    }

    fn call(client: &mut SubtitleServices, media: &Path, mut action: Value) -> Value {
        action["media"] = json!(media);
        if action.get("private").is_none() {
            action["private"] = json!(false);
        }
        client.request(action.to_string().as_bytes())
    }

    fn jellyfin(client: &mut SubtitleServices, mut action: Value) -> Value {
        action["jellyfin"] = json!(true);
        if action.get("private").is_none() {
            action["private"] = json!(false);
        }
        client.request(action.to_string().as_bytes())
    }

    const SAMPLE: &str = "1\n00:00:01,000 --> 00:00:02,500\nHello\n";

    fn stub() -> SubtitleServices {
        SubtitleServices {
            providers: Providers {
                search: |title, language, imdb, key| {
                    assert_eq!(title, "One & Two");
                    assert_eq!(language, "rus");
                    assert!(imdb.is_none());
                    assert_eq!(key, Some("session-only"));
                    Ok(json!({
                        "results":[{"id":"internal-id","title":"Example","language":"rus","provider":"Example"}],
                        "notice":"Second provider unavailable."
                    }))
                },
                fetch: |id| {
                    assert_eq!(id, "internal-id");
                    Ok(SAMPLE.to_owned())
                },
            },
            ..Default::default()
        }
    }

    fn find() -> Value {
        json!({"action":"find","title":"One & Two","language":"rus","key":"session-only"})
    }

    #[test]
    fn edited_lookup_returns_opaque_results_and_playback_only_preview_once() {
        let mut client = stub();
        let result = jellyfin(&mut client, find());
        assert_eq!(result["notice"], "Second provider unavailable.");
        assert_eq!(result["results"][0]["provider"], "Example");
        assert!(!result.to_string().contains("session-only"));
        assert!(!result.to_string().contains("internal-id"));
        let id = &result["results"][0]["id"];
        let preview = jellyfin(&mut client, json!({"action":"download","id":id}));
        assert_eq!(preview["rows"][0]["text"], "Hello");
        assert!(preview.get("path").is_none() && preview.get("srt").is_none());
        assert_eq!(
            jellyfin(&mut client, json!({"action":"save"})),
            json!({"srt":SAMPLE,"language":"rus"})
        );
        assert_eq!(
            jellyfin(&mut client, json!({"action":"save"}))["error"],
            PREVIEW_FIRST
        );
    }

    #[test]
    fn stale_results_do_not_cross_windows_searches_or_movies() {
        let (root, movie) = movie();
        let other = root.path().join("Other.mp4");
        fs::write(&other, []).unwrap();
        let mut client = stub();
        let hits = call(&mut client, &movie, find());
        let fetch = json!({"action":"download","id":hits["results"][0]["id"]});
        let stale = "Search again for the current movie.";
        assert_eq!(call(&mut stub(), &movie, fetch.clone())["error"], stale);
        assert_eq!(call(&mut client, &other, fetch.clone())["error"], stale);
        assert_eq!(jellyfin(&mut client, fetch.clone())["error"], stale);
        let next = call(&mut client, &movie, find());
        assert_eq!(call(&mut client, &movie, fetch)["error"], stale);
        let current = json!({"action":"download","id":next["results"][0]["id"]});
        assert_eq!(call(&mut client, &movie, current)["count"], 1);
        let path = movie.with_extension("srt");
        assert!(!path.exists());
        assert_eq!(
            call(&mut client, &movie, json!({"action":"save"}))["path"],
            json!(path)
        );
        assert_eq!(fs::read_to_string(path).unwrap(), SAMPLE);
    }

    #[test]
    fn private_sessions_block_network_and_invalidate_downloads_and_previews() {
        let mut client = stub();
        let result = jellyfin(&mut client, find());
        let id = &result["results"][0]["id"];
        let download = json!({"action":"download","id":id});
        let mut private = download.clone();
        private["private"] = true.into();
        assert_eq!(jellyfin(&mut client, private)["error"], PROTECTED);
        assert!(jellyfin(&mut client, download)["error"].is_string());
        let mut private = find();
        private["private"] = true.into();
        assert_eq!(jellyfin(&mut client, private)["error"], PROTECTED);
        assert_eq!(
            jellyfin(&mut client, json!({"action":"extract","private":true}))["error"],
            PROTECTED
        );

        let (_root, media) = movie();
        let hits = call(&mut client, &media, find());
        let download = json!({"action":"download","id":hits["results"][0]["id"]});
        assert_eq!(call(&mut client, &media, download)["count"], 1);
        assert_eq!(
            call(&mut client, &media, json!({"action":"save","private":true}))["error"],
            PROTECTED
        );
        assert_eq!(
            call(&mut client, &media, json!({"action":"save"}))["error"],
            PREVIEW_FIRST
        );
        assert!(!media.with_extension("srt").exists());
    }

    #[test]
    fn expired_stream_does_not_fall_back_to_sharing_its_title() {
        let mut client = SubtitleServices::for_stream("expired");
        client.providers.search = |_, _, _, _| panic!("must not share a stale title");
        let mut request = find();
        request["use_movie_id"] = true.into();
        assert_eq!(
            jellyfin(&mut client, request)["error"],
            "Playback changed. Reopen Get Subtitles."
        );
    }

    #[test]
    fn malformed_or_cancelled_upload_removes_audio_and_invalidates_preview() {
        for cancel in [true, false] {
            let mut client = stub();
            let hits = jellyfin(&mut client, find());
            let download = json!({"action":"download","id":hits["results"][0]["id"]});
            assert_eq!(jellyfin(&mut client, download)["count"], 1);
            let audio = tempfile::Builder::new()
                .suffix(".m4a")
                .tempfile()
                .unwrap()
                .into_temp_path();
            let path = audio.to_path_buf();
            client.upload = Some(UploadPlan {
                media: None,
                origin: "https://example.invalid".into(),
                ip: None,
                start: 1.0,
                end: 3.0,
                audio: Some(audio),
                again: false,
            });
            assert!(path.exists());
            if cancel {
                assert_eq!(
                    jellyfin(&mut client, json!({"action":"discard"})),
                    json!({})
                );
            } else {
                assert_eq!(client.request(b"invalid")["error"], INVALID);
            }
            assert!(!path.exists());
            assert_eq!(
                jellyfin(&mut client, json!({"action":"extract"}))["error"],
                INVALID
            );
            assert_eq!(
                jellyfin(&mut client, json!({"action":"save"}))["error"],
                PREVIEW_FIRST
            );
        }
    }

    #[test]
    fn ambiguous_sources_and_unexpected_actions_are_rejected_before_lookup() {
        let mut client = stub();
        client.providers.search = |_, _, _, _| panic!("unexpected lookup");
        let (_root, media) = movie();
        for action in [
            json!({"action":"find", "title":"Film", "language":"eng", "media":media}),
            json!({"action":"find", "title":"Film", "language":"eng", "media":null}),
            json!({"action":"find", "title":"Film", "language":"eng", "url":"unexpected"}),
            json!({"action":"suggest"}),
            json!({"action":"prepare", "server":"https://example.invalid", "token":"fixture",
                   "start":"0", "end":"1", "duration":10}),
        ] {
            assert!(jellyfin(&mut client, action)["error"].is_string());
        }
    }

    #[test]
    fn jellyfin_loads_the_original_srt_once_even_in_private_and_never_writes_a_sidecar() {
        let (root, media) = movie();
        let file = root.path().join("Downloaded.SRT");
        let text = "\u{feff}1\r\n00:00:01,000 --> 00:00:02,500\r\n<i>Hello</i>\r\n";
        fs::write(&file, text).unwrap();
        let mut client = SubtitleServices::default();
        let local = json!({"action":"local", "path":file, "private":true});
        let save = json!({"action":"save", "private":true});
        let preview = jellyfin(&mut client, local.clone());
        assert_eq!(preview["rows"][0]["text"], "Hello");
        assert_eq!(preview["scribe"], false);
        assert!(call(&mut client, &media, save.clone())["error"].is_string());
        assert_eq!(jellyfin(&mut client, save.clone()), json!({"path":file}));
        assert!(jellyfin(&mut client, save.clone())["error"].is_string());
        assert_eq!(call(&mut client, &media, local)["count"], 1);
        assert!(jellyfin(&mut client, save)["error"].is_string());
        assert_eq!(fs::read_to_string(file).unwrap(), text);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
    }

    #[test]
    fn jellyfin_plays_a_copy_without_reversed_cues_under_the_name_of_the_file() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("Episode.rus.srt");
        let good = "1\n00:00:01,000 --> 00:00:02,500\nHello\n\n";
        let text = format!("{good}2\n00:00:04,000 --> 00:00:03,000\nBack\n");
        fs::write(&file, &text).unwrap();
        let mut client = SubtitleServices::default();
        let local = json!({"action":"local", "path":file});
        let save = json!({"action":"save"});
        assert_eq!(jellyfin(&mut client, local.clone())["count"], 1);
        assert_eq!(
            jellyfin(&mut client, save.clone()),
            json!({"srt":good, "language":"und", "name":"Episode.rus.srt"})
        );
        assert_eq!(jellyfin(&mut client, local.clone())["count"], 1);
        fs::write(&file, text.replace("Hello", "Other")).unwrap();
        assert_eq!(jellyfin(&mut client, save.clone())["error"], CHANGED);
        fs::write(&file, &text).unwrap();
        // No copies in a private session.
        let private = |mut action: Value| {
            action["private"] = true.into();
            action
        };
        assert_eq!(jellyfin(&mut client, private(local))["count"], 1);
        assert_eq!(jellyfin(&mut client, private(save)), json!({"path":file}));
        assert_eq!(fs::read_to_string(file).unwrap(), text);
    }

    #[test]
    fn jellyfin_refuses_changed_missing_or_invalid_subtitles_and_scribe_exports() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("Downloaded.srt");
        let text = "1\n00:00:01,000 --> 00:00:02,500\nHello\n";
        let mut client = SubtitleServices::default();
        let local = json!({"action":"local", "path":file});
        let save = json!({"action":"save"});
        fs::write(&file, text).unwrap();
        assert_eq!(jellyfin(&mut client, local.clone())["count"], 1);
        fs::write(&file, text.replace("Hello", "Other")).unwrap();
        assert!(jellyfin(&mut client, save.clone())["error"].is_string());
        assert_eq!(jellyfin(&mut client, local.clone())["count"], 1);
        fs::remove_file(&file).unwrap();
        assert!(jellyfin(&mut client, save.clone())["error"].is_string());
        for invalid in [b"\xff".as_slice(), b"no cues"] {
            fs::write(&file, invalid).unwrap();
            assert!(jellyfin(&mut client, local.clone())["error"].is_string());
        }
        fs::write(&file, text).unwrap();
        assert_eq!(jellyfin(&mut client, local)["count"], 1);
        let export = root.path().join("segments.json");
        fs::write(&export, EXPORT).unwrap();
        let import = json!({"action":"local", "path":export});
        assert!(jellyfin(&mut client, import)["error"].is_string());
        assert!(jellyfin(&mut client, save)["error"].is_string());
    }

    #[test]
    fn scribe_keeps_speaker_rtl_and_paragraph_timing_after_clip_offset() {
        let text = convert(EXPORT.as_bytes(), Some(41), 3599.99).unwrap();
        assert_eq!(
            text,
            "1\n01:00:00,000 --> 01:00:01,790\nA: Hello world\n\n2\n01:00:01,990 --> 01:00:24,415\nשלום 123\n\n"
        );
        let cues = srt::parse(Some(&text));
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[1].text, "שלום 123");
        assert_eq!(convert(EXPORT.as_bytes(), Some(99), 0.0), Err(TIMING));
    }

    fn with_words(words: Value, text: &str) -> Value {
        json!({"start":1.2, "end":30.0, "text":text, "speaker":"speaker_0", "words":words})
    }

    #[test]
    fn scribe_words_become_short_cues_with_the_clip_offset() {
        let words: Vec<_> =
            "One long paragraph of a talk goes on and on, and then it ends. After that \
             somebody asks a question about it, and the answer takes a while as well."
                .split(' ')
                .enumerate()
                .map(|(i, text)| {
                    let start = 1.2 + i as f64 * 0.4;
                    json!({"start":start, "end":start + 0.3, "text":text, "type":"word"})
                })
                .collect();
        let text = words
            .iter()
            .map(|w| w["text"].as_str().unwrap())
            .collect::<Vec<_>>()
            .join(" ");
        let export = json!({"transcript_id":7, "segments":[with_words(json!(words), &text)]});
        let track = convert(export.to_string().as_bytes(), Some(7), 100.0).unwrap();
        let cues = srt::parse(Some(&track));
        assert_eq!(cues.len(), 2, "{track}");
        assert!((cues[0].start_seconds - 101.2).abs() < 0.001, "{track}");
        assert!(
            cues.iter()
                .all(|cue| cue.end_seconds - cue.start_seconds <= 7.0),
            "{track}"
        );
        assert!(!track.contains("speaker_0"), "{track}");
    }

    #[test]
    fn scribe_words_take_their_spaces_from_the_paragraph() {
        let word = |text: &str, start: f64| json!({"start":start, "end":start + 0.2, "text":text, "type":"word"});
        let export = json!({"transcript_id":7, "segments":[with_words(
            json!([
                word("שלום", 1.2), word(",", 1.4), word("<b>", 1.6),
                {"start":null, "end":null, "text":"OK", "type":"word"},
                {"start":2.0, "end":2.4, "text":"(laughter)", "type":"audio_event"},
                word("123", 2.5),
            ]),
            "שלום, <b> OK (laughter) 123",
        )]});
        let track = convert(export.to_string().as_bytes(), None, 0.0).unwrap();
        assert_eq!(srt::parse(Some(&track))[0].text, "שלום, ‹b› OK 123");
    }

    fn spoken(start: f64, text: &str, speaker: &str) -> Value {
        json!({"start":start, "end":start+0.4, "text":text, "speaker":speaker,
            "words":[{"start":start,"end":start+0.4,"text":text}]})
    }

    fn transcript_track(segments: Value) -> String {
        let export = json!({"transcript_id":7,"segments":segments});
        convert(export.to_string().as_bytes(), Some(7), 0.0).unwrap()
    }

    fn edited_segment(text: &str) -> serde_json::Value {
        let words: Vec<_> = "one two three four five six seven eight nine"
            .split_whitespace()
            .enumerate()
            .map(|(i, text)| {
                let start = i as f64 * 1.25;
                json!({"start":start, "end":start + 0.5, "text":text})
            })
            .collect();
        json!({"start":0.0, "end":11.0, "text":text, "words":words})
    }

    fn check_manual_edit(text: &str, slots: &[Option<usize>]) {
        let value = edited_segment(text);
        let segment: Segment = serde_json::from_value(value.clone()).unwrap();
        let words = segment.timed_words(&segment.speech_text(), 0.0, None);
        assert_eq!(words.len(), slots.len());
        for ((word, token), slot) in words.iter().zip(text.split_whitespace()).zip(slots) {
            assert_eq!(word.text, token);
            assert_eq!(
                word.time,
                slot.map(|i| {
                    let start = i as f64 * 1.25;
                    (start, start + 0.5)
                })
            );
        }
        let track = transcript_track(json!([value]));
        let cues = srt::parse(Some(&track));
        let rendered: Vec<_> = cues
            .iter()
            .flat_map(|cue| cue.text.split_whitespace())
            .collect();
        assert_eq!(rendered.join(" "), text, "{track}");
        assert!(
            cues.iter()
                .all(|cue| cue.end_seconds - cue.start_seconds <= 7.0),
            "{track}"
        );
    }

    #[test]
    fn manual_edit_multiple_replacements_keep_their_slots() {
        check_manual_edit(
            "one too tree four five six even eight nine",
            &(0..9).map(Some).collect::<Vec<_>>(),
        );
    }

    #[test]
    fn manual_edit_insertion_does_not_steal_a_prefix_match() {
        let mut slots: Vec<_> = (0..9).map(Some).collect();
        slots.insert(3, None);
        check_manual_edit(
            "one two three fourth four five six seven eight nine",
            &slots,
        );
    }

    #[test]
    fn manual_edit_deletion_skips_only_the_removed_slot() {
        let mut slots: Vec<_> = (0..9).map(Some).collect();
        slots.remove(3);
        check_manual_edit("one two three five six seven eight nine", &slots);
    }

    #[test]
    fn manual_edit_unrelated_rewrite_uses_paragraph_bounds() {
        let text = "a different story with one incidental match in it";
        let track = transcript_track(json!([edited_segment(text)]));
        let cues = srt::parse(Some(&track));
        assert_eq!(cues.len(), 1, "{track}");
        assert_eq!(cues[0].text, text);
        assert_eq!((cues[0].start_seconds, cues[0].end_seconds), (0.0, 11.0));
    }

    #[test]
    fn manual_edit_keeps_short_cues_and_displays_the_correction() {
        let words: Vec<_> = "one two three four old six seven eight nine"
            .split_whitespace()
            .enumerate()
            .map(|(i, text)| {
                let start = i as f64 * 1.2;
                json!({"start":start, "end":start + 0.66, "text":text})
            })
            .collect();
        let text = "one two three four new six seven eight nine";
        let track = transcript_track(json!([{
            "start":0.0, "end":10.26, "text":text, "words":words
        }]));
        let cues = srt::parse(Some(&track));
        let rendered = cues
            .iter()
            .flat_map(|cue| cue.text.split_whitespace())
            .collect::<Vec<_>>();
        assert_eq!(rendered.join(" "), text, "{track}");
        assert!(
            cues.iter()
                .all(|cue| cue.end_seconds - cue.start_seconds <= 7.0),
            "{track}"
        );
    }

    #[test]
    fn manual_edit_preserves_word_times_even_when_the_old_word_recurs() {
        let segment: Segment = serde_json::from_value(json!({
            "start":0.0, "end":10.26, "text":"cart (music) car park",
            "words":[
                {"start":0.2,"end":0.8,"text":"car"},
                {"type":"audio_event","text":"(music)"},
                {"start":4.1,"end":4.9,"text":"car"},
                {"start":9.0,"end":9.5,"text":"park"}
            ]
        }))
        .unwrap();
        let words = segment.timed_words(&segment.speech_text(), 0.0, None);
        let speech: Vec<_> = words
            .iter()
            .filter(|word| word.kind == TokenKind::Word)
            .map(|word| (word.text.as_str(), word.time))
            .collect();
        assert_eq!(
            speech,
            [
                ("cart", Some((0.2, 0.8))),
                ("car", Some((4.1, 4.9))),
                ("park", Some((9.0, 9.5))),
            ]
        );
    }

    #[test]
    fn only_the_disordered_paragraph_loses_word_timing() {
        let track = transcript_track(json!([
            spoken(0.0,"Before","a"),
            {"start":2.0,"end":13.0,"speaker":"b","text":"bad order","words":[
                {"start":3.0,"end":3.4,"text":"bad"},
                {"start":2.0,"end":2.4,"text":"order"}]},
            spoken(14.0,"After","c")
        ]));
        let cues = srt::parse(Some(&track));
        assert_eq!(
            cues.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            ["Before", "b: bad order", "After"]
        );
        assert_eq!((cues[1].start_seconds, cues[1].end_seconds), (2.0, 13.0));
    }

    #[test]
    fn a_sound_only_segment_neither_appears_nor_breaks_the_sentence() {
        let track = transcript_track(json!([
            spoken(0.0,"Hello","speaker_0"),
            {"start":0.5,"end":1.0,"text":"[music]","speaker":"speaker_0",
             "words":[{"start":0.5,"end":1.0,"type":"audio_event","text":"[music]"}]},
            spoken(1.2,"world","speaker_0")
        ]));
        let cues = srt::parse(Some(&track));
        assert_eq!(cues.len(), 1, "{track}");
        assert_eq!(cues[0].text, "Hello world");
    }

    #[test]
    fn chunk_numbers_do_not_change_the_speaker() {
        let track = transcript_track(json!([
            spoken(0.0, "See", "c1_speaker_0"),
            spoken(1.2, "you", "c2_speaker_0"),
            spoken(2.4, "Bye", "c2_speaker_1")
        ]));
        let cues = srt::parse(Some(&track));
        assert_eq!(
            cues.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            ["See you", "- Bye"]
        );
    }

    #[test]
    fn sparse_word_times_keep_the_full_paragraph_and_its_span() {
        for words in [
            json!([{"start":8.0,"end":8.2,"text":"one"},{"text":"two"},{"text":"three"},{"text":"four"}]),
            json!([{"start":8.0,"end":8.2,"text":"one"}]),
        ] {
            let track = transcript_track(json!([with_words(words, "one two three four")]));
            let cues = srt::parse(Some(&track));
            assert_eq!(cues.len(), 1);
            assert_eq!((cues[0].start_seconds, cues[0].end_seconds), (1.2, 30.0));
            assert_eq!(cues[0].text, "speaker_0: one two three four");
        }
    }

    #[test]
    fn missing_speech_stays_in_place_with_or_without_event_annotations() {
        let hello = json!({"start":2.0, "end":2.3, "text":"Hello"});
        let world = json!({"start":2.4, "end":2.7, "text":"world"});
        let event = json!({"type":"audio_event", "text":"(music)", "start":1.2, "end":1.5});
        for (text, words, expected) in [
            ("", json!([event, hello, world]), "Hello world"),
            ("(music) Hello world", json!([event, hello]), "Hello world"),
            ("Hello world", json!([hello]), "Hello world"),
            ("Hello world", json!([world]), "Hello world"),
            (
                "Hello dear world",
                json!([hello, world]),
                "Hello dear world",
            ),
            ("Hello, world!", json!([hello]), "Hello, world!"),
            ("Hello — world!", json!([hello]), "Hello — world!"),
            (
                "今天真好。",
                json!([
                    {"start":2.0,"end":2.3,"text":"今天"},
                    {"start":2.4,"end":2.7,"text":"好"}
                ]),
                "今天真好。",
            ),
        ] {
            let track = transcript_track(json!([with_words(words, text)]));
            let cues = srt::parse(Some(&track));
            assert_eq!(cues.len(), 1, "{track}");
            assert_eq!(cues[0].text, expected, "{track}");
            assert!(cues[0].end_seconds < 4.0, "{track}");
        }
    }

    #[test]
    fn mismatched_speech_falls_back_to_the_event_free_paragraph() {
        let words = json!([
            {"type":"audio_event", "text":"(music)"},
            {"start":2.0, "end":2.3, "text":"Goodbye"}
        ]);
        let track = transcript_track(json!([with_words(words, "(music) Hello world")]));
        let cues = srt::parse(Some(&track));
        assert_eq!(cues[0].text, "speaker_0: Hello world");
        assert_eq!((cues[0].start_seconds, cues[0].end_seconds), (1.2, 30.0));
    }

    #[test]
    fn an_event_time_cannot_replace_untimed_speech() {
        let words = json!([
            {"start":1.2,"end":1.4,"text":"(noise)","type":"audio_event"},
            {"text":"Hello"}
        ]);
        let export = json!({"transcript_id":7, "segments":[with_words(words, "Hello")]});
        let track = convert(export.to_string().as_bytes(), None, 0.0).unwrap();
        assert_eq!(srt::parse(Some(&track))[0].text, "speaker_0: Hello");
    }

    #[test]
    fn event_only_timestamps_render_speech_as_paragraph_without_event_text_in_mixed_files() {
        // Standalone segment with timestamps ONLY on audio_event, speech in segment.text.
        let single = transcript_track(json!([{
            "start": 1.0,
            "end": 9.5,
            "speaker": null,
            "text": "(music) Quiet opening line",
            "words": [{"start": 1.0, "end": 1.5, "type": "audio_event", "text": "(music)"}]
        }]));
        let single_cues = srt::parse(Some(&single));
        assert_eq!(single_cues.len(), 1, "{single}");
        assert_eq!(
            (single_cues[0].start_seconds, single_cues[0].end_seconds),
            (1.0, 9.5)
        );
        assert_eq!(single_cues[0].text, "Quiet opening line");

        // Mixed file: timed segments before and after stay cut into short cues, while
        // event-only-timed segments render speech as full paragraphs without event text.
        let timed_segment = |from: f64, speaker: &str, sentence: &str| {
            let words: Vec<_> = sentence
                .split(' ')
                .enumerate()
                .map(|(i, w)| {
                    let s = from + i as f64 * 0.45;
                    json!({"start": s, "end": s + 0.35, "text": w, "type": "word"})
                })
                .collect();
            let end = from + words.len() as f64 * 0.45;
            json!({"start":from, "end":end, "speaker":speaker, "text":sentence, "words":words})
        };

        let before = "We arrived at the station early in the morning, and we waited on the platform until the train doors finally opened.";
        let after = "After the break everyone returned to their seats, and the speaker answered three more questions from the back row.";
        let track = transcript_track(json!([
            timed_segment(0.0, "speaker_0", before),
            {
                "start": 14.0,
                "end": 25.0,
                "speaker": "speaker_0",
                "text": "(laughter) Welcome back to the second part of our evening talk.",
                "words": [
                    {"start": 14.2, "end": 14.8, "type": "audio_event", "text": "(laughter)"}
                ]
            },
            {
                "start": 26.0,
                "end": 36.0,
                "speaker": "speaker_1",
                "text": "Thank you [applause] all.",
                "words": [
                    {"start": 26.1, "end": 26.5, "type": "audio_event", "text": "[applause]"},
                    {"start": null, "end": null, "type": "word", "text": "Thank"},
                    {"start": null, "end": null, "type": "word", "text": "you"},
                    {"start": null, "end": null, "type": "word", "text": "all."}
                ]
            },
            timed_segment(37.0, "speaker_1", after),
        ]));
        let cues = srt::parse(Some(&track));
        assert!(!track.contains("laughter"), "{track}");
        assert!(!track.contains("applause"), "{track}");

        let p1 = cues
            .iter()
            .find(|c| (c.start_seconds - 14.0).abs() < 1e-6)
            .expect("event-only segment rendered as paragraph");
        assert_eq!(p1.end_seconds, 25.0);
        assert_eq!(
            p1.text,
            "speaker_0: Welcome back to the second part of our evening talk."
        );

        let p2 = cues
            .iter()
            .find(|c| (c.start_seconds - 26.0).abs() < 1e-6)
            .expect("untimed speech with timed event rendered as paragraph");
        assert_eq!(p2.end_seconds, 36.0);
        assert_eq!(p2.text, "speaker_1: Thank you all.");

        let before_cues: Vec<_> = cues.iter().filter(|c| c.end_seconds <= 14.0).collect();
        let after_cues: Vec<_> = cues.iter().filter(|c| c.start_seconds >= 37.0).collect();
        assert!(
            before_cues.len() >= 2,
            "neighbor before stays short: {before_cues:?}"
        );
        assert!(
            after_cues.len() >= 2,
            "neighbor after stays short: {after_cues:?}"
        );
        assert!(
            before_cues
                .iter()
                .chain(after_cues.iter())
                .all(|c| c.end_seconds - c.start_seconds <= 7.001),
            "{cues:?}"
        );
    }

    #[test]
    fn cjk_segments_join_without_extra_spaces_while_latin_and_hebrew_keep_theirs() {
        let zh = transcript_track(json!([
            {"start": 0.0, "end": 0.6, "speaker": "speaker_0", "text": "今天天气", "words": [
                {"start": 0.0, "end": 0.3, "text": "今天"},
                {"start": 0.3, "end": 0.6, "text": "天气"}
            ]},
            {"start": 0.7, "end": 1.3, "speaker": "speaker_0", "text": "真不错", "words": [
                {"start": 0.7, "end": 1.0, "text": "真"},
                {"start": 1.0, "end": 1.3, "text": "不错"}
            ]}
        ]));
        assert_eq!(srt::parse(Some(&zh))[0].text, "今天天气真不错");

        let ja = transcript_track(json!([
            spoken(0.0, "今日は", "speaker_0"),
            spoken(0.5, "いい天気。", "speaker_0")
        ]));
        assert_eq!(srt::parse(Some(&ja))[0].text, "今日はいい天気。");

        let en = transcript_track(json!([
            spoken(0.0, "Good", "speaker_0"),
            spoken(0.5, "morning", "speaker_0")
        ]));
        assert_eq!(srt::parse(Some(&en))[0].text, "Good morning");

        let he = transcript_track(json!([
            spoken(0.0, "בוקר", "speaker_0"),
            spoken(0.5, "טוב", "speaker_0")
        ]));
        assert_eq!(srt::parse(Some(&he))[0].text, "בוקר טוב");
    }

    #[test]
    fn every_source_word_is_preserved_in_order_across_mixed_segments() {
        let segments = json!([
            spoken(0.0, "Good", "speaker_0"),
            spoken(0.5, "morning", "speaker_0"),
            {
                "start": 2.0,
                "end": 11.0,
                "speaker": "speaker_0",
                "text": "(cough) שלום לכל האורחים שהגיעו הבוקר",
                "words": [
                    {"start": 2.1, "end": 2.4, "type": "audio_event", "text": "(cough)"}
                ]
            },
            spoken(12.0, "שלום", "speaker_1"),
            spoken(12.5, "עולם", "speaker_1"),
            {"start": 15.0, "end": 15.6, "speaker": "speaker_1", "text": "今天", "words": [
                {"start": 15.0, "end": 15.3, "text": "今"},
                {"start": 15.3, "end": 15.6, "text": "天"}
            ]},
            {"start": 15.7, "end": 16.3, "speaker": "speaker_1", "text": "出发", "words": [
                {"start": 15.7, "end": 16.0, "text": "出"},
                {"start": 16.0, "end": 16.3, "text": "发"}
            ]},
            {
                "start": 17.0,
                "end": 18.0,
                "speaker": "speaker_0",
                "text": "Wait here",
                "words": [
                    {"start": 17.0, "end": 17.4, "type": "word", "text": "Wait"},
                    {"start": null, "end": null, "type": "word", "text": "here"}
                ]
            }
        ]);
        let track = transcript_track(segments);
        let cues = srt::parse(Some(&track));
        assert!(!track.contains("cough"), "{track}");
        let texts: Vec<_> = cues
            .iter()
            .flat_map(|c| c.lines.lines())
            .map(|line| {
                line.strip_prefix("- ")
                    .or_else(|| line.strip_prefix("speaker_0: "))
                    .or_else(|| line.strip_prefix("speaker_1: "))
                    .unwrap_or(line)
            })
            .collect();
        assert_eq!(
            texts,
            [
                "Good morning",
                "שלום לכל האורחים שהגיעו הבוקר",
                "שלום עולם",
                "今天出发",
                "Wait here",
            ],
            "no word is lost or moved: {track}"
        );
    }

    #[test]
    fn a_paragraph_without_usable_word_times_stays_whole() {
        let timed = json!([{"start":31.0, "end":31.4, "text":"Yes.", "type":"word"}]);
        let export = json!({"transcript_id":7, "segments":[
            with_words(json!([]), "No words here"),
            {"start":31.0, "end":32.0, "text":"Yes.", "speaker":null, "words":timed},
            {"start":33.0, "end":34.0, "text":"a b", "speaker":null, "words":[
                {"start":33.5, "end":33.6, "text":"a", "type":"word"},
                {"start":33.0, "end":33.1, "text":"b", "type":"word"},
            ]},
        ]});
        let track = convert(export.to_string().as_bytes(), None, 0.0).unwrap();
        let texts: Vec<_> = srt::parse(Some(&track))
            .into_iter()
            .map(|cue| cue.text)
            .collect();
        assert_eq!(texts, ["speaker_0: No words here", "Yes.", "a b"]);
    }

    #[test]
    fn invalid_timing_and_untimed_text_do_not_produce_a_track() {
        for value in [
            json!({"transcript_id":7, "segments":[]}),
            json!({"transcript_id":7, "text":"no timing"}),
            json!({"transcript_id":7, "segments":[{"start":1.0, "end":1.0001, "text":"too short"}]}),
            json!({"transcript_id":7, "segments":[{"start":-1, "end":2, "text":"negative"}]}),
            json!({"transcript_id":7, "segments":[{"start":1, "end":2, "text":"  "}]}),
            json!({"transcript_id":7, "segments":[{"start":3, "end":4, "text":"a"}, {"start":1, "end":2, "text":"b"}]}),
        ] {
            assert!(convert(value.to_string().as_bytes(), None, 0.0).is_err());
        }
        assert!(matches!(bounded(io::repeat(0), INVALID), Err(TOO_LARGE)));
    }

    #[test]
    fn local_preview_is_bound_to_the_movie_and_never_replaces_an_existing_track() {
        let (root, media) = movie();
        let mut client = SubtitleServices::default();
        let export = root.path().join("segments.json");
        fs::write(&export, EXPORT).unwrap();
        let path = media.with_extension("scribe.srt");
        let reply = call(
            &mut client,
            &media,
            json!({"action":"local", "path":export, "private":true}),
        );
        assert_eq!(reply["rows"][0]["text"], "A: Hello world");
        assert_eq!(reply["count"], 2);
        assert_eq!(reply["paragraphs"], true);
        assert!(!path.exists());
        // A name can be taken between preview and save, including by another player.
        fs::write(&path, "existing").unwrap();
        fs::write(&export, "changed after preview").unwrap();
        let other = root.path().join("Other.mp4");
        fs::write(&other, []).unwrap();
        assert!(call(&mut client, &other, json!({"action":"save"}))["error"].is_string());
        assert!(!other.with_extension("scribe.srt").exists());
        let saved = call(
            &mut client,
            &media,
            json!({"action":"save", "private":true}),
        );
        let expected = media.with_extension("scribe.2.srt");
        assert_eq!(saved["path"], json!(expected));
        assert_eq!(
            fs::read_to_string(expected).unwrap(),
            convert(EXPORT.as_bytes(), None, 0.0).unwrap()
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "existing");
        assert!(call(&mut client, &media, json!({"action":"save"}))["error"].is_string());
    }

    #[test]
    fn malformed_srt_clears_a_previous_preview_and_valid_srt_keeps_its_formatting() {
        let (root, media) = movie();
        let mut client = SubtitleServices::default();
        let file = root.path().join("subtitle.SRT");
        let text = "\u{feff}1\r\n00:00:01,000 --> 00:00:02,500\r\n<i>Text</i>\r\n";
        fs::write(&file, text).unwrap();
        let action = json!({"action":"local", "path": file});
        let preview = call(&mut client, &media, action.clone());
        assert_eq!(preview["rows"][0]["text"], "Text");
        let saved = call(&mut client, &media, json!({"action":"save"}));
        assert_eq!(
            fs::read_to_string(saved["path"].as_str().unwrap()).unwrap(),
            text
        );
        assert_eq!(call(&mut client, &media, action.clone())["count"], 1);
        // A cue that ends before it begins costs only itself.
        fs::write(
            &file,
            format!("{text}\r\n2\r\n00:00:04,000 --> 00:00:03,000\r\nBack\r\n"),
        )
        .unwrap();
        assert_eq!(call(&mut client, &media, action.clone())["count"], 1);
        let saved = call(&mut client, &media, json!({"action":"save"}));
        let saved = fs::read_to_string(saved["path"].as_str().unwrap()).unwrap();
        assert_eq!(
            saved,
            format!("{text}\r\n"),
            "libmpv would show it for long"
        );
        fs::write(&file, "<html>sign in</html>").unwrap();
        assert_eq!(call(&mut client, &media, action)["error"], NO_CUES);
        assert!(call(&mut client, &media, json!({"action":"save"}))["error"].is_string());
    }

    #[test]
    fn metadata_suggests_an_editable_query_without_contacting_a_provider() {
        let (_root, media) = movie();
        let mut client = SubtitleServices::default();
        assert_eq!(suggestion(&media), "Film S02E04");
        fs::write(
            media.with_extension("nfo"),
            "<movie><title>One &amp; Two</title><year>2026</year></movie>",
        )
        .unwrap();
        let local = call(&mut client, &media, json!({"action":"suggest"}));
        assert_eq!(local, json!({"title":"One & Two 2026"}));
    }

    #[test]
    fn private_mode_blocks_every_online_entry_before_transport() {
        let (_root, media) = movie();
        let mut client = SubtitleServices::default();
        for mut action in [
            json!({"action":"find", "title":"Film", "language":"eng"}),
            json!({"action":"download","id":"missing"}),
            json!({"action":"fetch", "server":"", "token":"", "reference":"12"}),
            json!({"action":"upload", "server":"", "token":"", "audio":media}),
            json!({"action":"prepare", "server":"", "token":"", "start":"0","end":"1","duration":30}),
            json!({"action":"job", "server":"", "token":"", "id":1}),
        ] {
            action["private"] = json!(true);
            let reply = call(&mut client, &media, action);
            assert!(reply["error"].as_str().unwrap().contains("private session"));
        }
    }

    #[test]
    fn links_only_supply_ids_from_the_selected_origin() {
        let base = "https://example.invalid";
        for reference in [
            "41",
            "/transcripts/41",
            "/#/transcript/41",
            "/transcripts/41/segments.json",
        ] {
            let value = if reference == "41" {
                reference.to_owned()
            } else {
                format!("{base}{reference}")
            };
            assert_eq!(transcript_id(base, &value), Ok(41));
        }
        for suffix in [
            "/share/41",
            "/jobs/41",
            ".invalid/transcripts/41",
            "/transcripts/41?key=x",
            "/transcripts/0",
        ] {
            assert!(transcript_id(base, &format!("{base}{suffix}")).is_err());
        }
        let (_root, media) = movie();
        for server in [
            "http://example.invalid",
            "https://user@example.invalid",
            "https://example.invalid/a",
            "https://example.invalid?query",
            "https://example.invalid#fragment",
        ] {
            assert!(Scribe::new(Some(&media), false, server, "fixture", None).is_err());
        }
        assert!(Scribe::new(Some(&media), false, base, "bad\r\nheader", None).is_err());
        let client = Scribe::new(Some(&media), false, base, "fixture", None).unwrap();
        assert!(client.auth.as_ref().unwrap().is_sensitive());
        assert_eq!(client.base, base);
    }

    #[test]
    fn scribe_response_errors_do_not_include_the_reply_body() {
        let reply = |status: u16| {
            ureq::http::Response::builder()
                .status(status)
                .body(ureq::Body::builder().data(EXPORT.as_bytes()))
                .unwrap()
        };
        let bytes = Scribe::read(Ok(reply(200))).unwrap();
        assert_eq!(
            convert(&bytes, Some(41), 0.0).unwrap(),
            convert(EXPORT.as_bytes(), Some(41), 0.0).unwrap()
        );
        for status in [302, 307, 401, 403, 404, 413, 422, 429, 503] {
            let message = Scribe::read(Ok(reply(status))).unwrap_err();
            assert!(!message.contains("Hello"));
            assert!(message.len() < 150);
        }
    }

    #[test]
    fn upload_requires_a_fresh_plan_for_the_selected_origin_and_movie() {
        let (root, media) = movie();
        let mut client = SubtitleServices::default();
        let review = json!({"action":"prepare", "server":"https://example.invalid", "token":"fixture",
                            "start":"1:02", "end":"1:20", "duration":180});
        let upload = json!({"action":"upload", "server":"https://example.invalid", "token":"fixture",
                            "audio":root.path().join("missing.m4a")});
        let message = "Review the audio and Scribe destination before sending.";
        assert_eq!(call(&mut client, &media, upload.clone())["error"], message);
        assert_eq!(call(&mut client, &media, review.clone())["start"], 62.0);
        let mut wrong = upload.clone();
        wrong["server"] = json!("https://other.invalid");
        assert_eq!(call(&mut client, &media, wrong)["error"], message);
        assert_eq!(call(&mut client, &media, upload.clone())["error"], message);
        call(&mut client, &media, review.clone());
        let other = root.path().join("Other.mov");
        fs::write(&other, []).unwrap();
        assert_eq!(call(&mut client, &other, upload.clone())["error"], message);
        call(&mut client, &media, review);
        assert!(
            call(&mut client, &media, upload.clone())["error"]
                .as_str()
                .unwrap()
                .contains("extracted audio")
        );
        assert_eq!(call(&mut client, &media, upload)["error"], message);
    }

    #[test]
    fn generation_uses_a_checked_interval_and_anonymous_audio_with_side_effects_disabled() {
        assert_eq!(interval("1:02.5", "1:10", 90.0), Ok((62.5, 70.0)));
        assert!(interval("5", "3", 60.0).is_err());
        assert!(interval("0", "61", 60.0).is_err());
        assert!(interval("0", "15000", 18000.0).is_err());
        let (head, tail) = multipart("example", "audio.m4a", "audio/mp4");
        let fields: Vec<_> = head.split("--example\r\n").skip(1).collect();
        assert_eq!(
            fields,
            [
                "Content-Disposition: form-data; name=\"summarize\"\r\n\r\nfalse\r\n",
                "Content-Disposition: form-data; name=\"notify\"\r\n\r\nfalse\r\n",
                "Content-Disposition: form-data; name=\"file\"; filename=\"audio.m4a\"\r\nContent-Type: audio/mp4\r\n\r\n",
            ]
        );
        assert_eq!(tail, "\r\n--example--\r\n");
        let job = br#"{"job_id":3, "status":"done", "url":"ignored", "transcript":{"id":19}, "error":"ignored"}"#;
        assert_eq!(
            job_reply(job, Some(3)).unwrap(),
            json!({"job":3, "status":"done", "transcript":19})
        );
        assert!(job_reply(job, Some(4)).is_err());
    }
}

#[cfg(test)]
mod scribe_transport_tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn scribe_lan_requires_a_private_socket_and_no_credentials() {
        let origin = "https://scribe.example.invalid";
        let route = Some(Ipv4Addr::new(192, 168, 3, 4));
        let lan = Scribe::new(None, false, origin, "", route).unwrap();
        assert_eq!(lan.base, origin);
        assert!(lan.auth.is_none() && lan.lan.is_some());
        let bearer = Scribe::new(None, false, origin, "fixture", None).unwrap();
        assert!(bearer.auth.as_ref().unwrap().is_sensitive());
        assert!(bearer.lan.is_none());
        assert!(Scribe::new(None, false, origin, "", None).is_err());
        assert!(Scribe::new(None, false, origin, "fixture", route).is_err());
        assert!(Scribe::new(None, true, origin, "", route).is_err());
        for invalid in [
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::new(203, 0, 113, 2),
            Ipv4Addr::new(169, 254, 1, 2),
        ] {
            assert!(Scribe::new(None, false, origin, "", Some(invalid)).is_err());
        }
        for invalid in [
            "http://scribe.example.invalid",
            "https://localhost",
            "https://127.0.0.1",
            "https://[::1]",
            "https://scribe.example.invalid/path",
            "https://user@scribe.example.invalid",
        ] {
            assert!(Scribe::new(None, false, invalid, "", route).is_err());
        }
    }

    #[test]
    fn only_an_authenticated_lan_identity_unlocks_scribe() {
        let check = |status: u16, body: &str| {
            verify_lan_identity(
                ureq::http::Response::builder()
                    .status(status)
                    .body(ureq::Body::builder().data(body.as_bytes()))
                    .unwrap(),
            )
        };
        let valid = r#"{"authenticated":true,"kind":"trusted-lan","role":"lan","owner_id":null}"#;
        assert_eq!(check(200, valid), Ok(()));
        for status in [201, 206, 301, 307, 401, 403, 500] {
            assert!(check(status, valid).is_err());
        }
        for body in [
            "<html>Sign in</html>",
            r#"{"trusted_network":true}"#,
            r#"{"authenticated":false,"kind":"trusted-lan"}"#,
            r#"{"authenticated":true,"kind":"machine"}"#,
            r#"{"authenticated":true,"kind":"clerk"}"#,
            r#"{"authenticated":"true","kind":"trusted-lan"}"#,
        ] {
            assert!(check(200, body).is_err());
        }
        assert!(check(200, &format!("{valid}{}", " ".repeat(16_384))).is_err());
    }

    #[test]
    fn polling_waits_for_this_upload_to_finish_transcription() {
        for status in [
            "queued",
            "downloading",
            "transcribing",
            "summarizing",
            "failed",
            "archiving",
            "done",
        ] {
            let job = json!({"job_id":4, "status":status, "transcript":{"id":8}});
            let reply = job_reply(job.to_string().as_bytes(), Some(4)).unwrap();
            if matches!(status, "archiving" | "done") {
                assert_eq!(reply["transcript"], 8);
            } else {
                assert!(reply["transcript"].is_null());
            }
        }
    }
}

#[cfg(test)]
mod youtube_transcription_tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    const PAGE: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL0123456789";
    const AUDIO: &[u8] = b"fixture-aac-audio";

    /// What the fake Scribe server received: method, path, headers and body.
    #[derive(Debug)]
    struct Received {
        line: String,
        headers: String,
        body: Vec<u8>,
    }

    /// A loopback stand-in for the configured transcription service. It
    /// answers every request with the given JSON and records what it got.
    struct FakeScribe {
        origin: String,
        received: Arc<Mutex<Vec<Received>>>,
    }

    impl FakeScribe {
        fn start(reply: &'static str) -> Self {
            Self::answering("201 Created", reply, || {})
        }

        /// Reads a whole request, runs `received`, then answers.
        fn answering(
            status: impl Into<String>,
            reply: &'static str,
            before_reply: impl Fn() + Send + 'static,
        ) -> Self {
            let status = status.into();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let received = Arc::new(Mutex::new(Vec::new()));
            let log = Arc::clone(&received);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { return };
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() {
                        continue;
                    }
                    let mut headers = String::new();
                    let mut length = 0usize;
                    loop {
                        let mut header = String::new();
                        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                            break;
                        }
                        if let Some(value) =
                            header.to_ascii_lowercase().strip_prefix("content-length:")
                        {
                            length = value.trim().parse().unwrap_or(0);
                        }
                        headers.push_str(&header);
                    }
                    let mut body = vec![0; length];
                    let complete = reader.read_exact(&mut body).is_ok();
                    log.lock().unwrap().push(Received {
                        line: line.trim_end().to_owned(),
                        headers,
                        body,
                    });
                    if complete {
                        before_reply();
                        let _ = write!(
                            stream,
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                            reply.len()
                        );
                    }
                }
            });
            Self { origin, received }
        }

        fn requests(&self) -> usize {
            self.received.lock().unwrap().len()
        }
    }

    /// A fixture extractor: writes known audio into the staging directory
    /// and counts how often it ran.
    fn fixture_audio(
        calls: &Arc<AtomicUsize>,
        pages: &Arc<Mutex<Vec<String>>>,
    ) -> TranscriptionAudio {
        let calls = Arc::clone(calls);
        let pages = Arc::clone(pages);
        Box::new(move |page, staging, _cancel| {
            calls.fetch_add(1, Ordering::SeqCst);
            pages.lock().unwrap().push(page.to_owned());
            let file = staging.join("audio.m4a");
            std::fs::write(&file, AUDIO).unwrap();
            Ok(file)
        })
    }

    fn send(client: &mut SubtitleServices, mut action: Value) -> Value {
        action["youtube"] = json!(true);
        if action.get("private").is_none() {
            action["private"] = json!(false);
        }
        PLAIN_HTTP.with(|allowed| allowed.set(true));
        let reply = client.request(action.to_string().as_bytes());
        PLAIN_HTTP.with(|allowed| allowed.set(false));
        reply
    }

    fn prepare(origin: &str) -> Value {
        json!({"action":"prepare", "server":origin, "token":"fixture", "start":"0", "end":"0", "duration":754.0})
    }

    fn upload(origin: &str) -> Value {
        json!({"action":"upload", "server":origin, "token":"fixture", "audio":""})
    }

    fn window(calls: &Arc<AtomicUsize>, pages: &Arc<Mutex<Vec<String>>>) -> SubtitleServices {
        SubtitleServices::for_youtube(PAGE, "A Talk: \"Part 1\"/2", fixture_audio(calls, pages))
            .expect("a public video page")
    }

    fn ask(origin: &str) -> Result<ServerAnswer> {
        PLAIN_HTTP.with(|allowed| allowed.set(true));
        let answer = ask_server(origin, None);
        PLAIN_HTTP.with(|allowed| allowed.set(false));
        answer
    }

    #[test]
    fn asking_a_server_never_shows_it_a_token() {
        let scribe = FakeScribe::answering("401 Unauthorized", "{}", || {});
        assert_eq!(ask(&scribe.origin), Ok(ServerAnswer::WantsToken));
        let received = scribe.received.lock().unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].line, "GET /api/auth/me HTTP/1.1");
        assert!(
            !received[0]
                .headers
                .to_ascii_lowercase()
                .contains("authorization")
        );
        assert!(received[0].body.is_empty());

        let other = FakeScribe::answering("200 OK", "<html>Another site</html>", || {});
        assert_eq!(ask(&other.origin), Err(BAD_REPLY));
        assert_eq!(ask_server(&scribe.origin, None), Err(SERVER), "HTTPS only");
    }

    #[test]
    fn a_redirect_never_leads_to_another_server() {
        let other = FakeScribe::start(r#"{"job_id":5,"status":"queued"}"#);
        let moved = format!("302 Found\r\nLocation: {}/jobs/upload", other.origin);
        let scribe = FakeScribe::answering(moved, "{}", || {});
        let mut client = window(&Arc::default(), &Arc::default());
        send(&mut client, prepare(&scribe.origin));
        send(&mut client, json!({"action":"extract"}));

        assert!(send(&mut client, upload(&scribe.origin))["error"].is_string());
        assert_eq!((scribe.requests(), other.requests()), (1, 0));
    }

    #[test]
    fn a_cancel_after_the_whole_upload_keeps_the_job() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut client = window(&calls, &Arc::default());
        let cancel = client.cancel_flag();
        // The server has read the whole body when the user presses Cancel.
        let scribe = FakeScribe::answering(
            "201 Created",
            r#"{"job_id":5,"status":"queued"}"#,
            move || cancel.store(true, Ordering::Release),
        );
        send(&mut client, prepare(&scribe.origin));
        send(&mut client, json!({"action":"extract"}));
        assert_eq!(send(&mut client, upload(&scribe.origin))["job"], 5);

        // A refusal after the same late Cancel is still only a cancel.
        let mut client = window(&calls, &Arc::default());
        let cancel = client.cancel_flag();
        let scribe = FakeScribe::answering("503 Unavailable", "{}", move || {
            cancel.store(true, Ordering::Release);
        });
        send(&mut client, prepare(&scribe.origin));
        send(&mut client, json!({"action":"extract"}));
        assert_eq!(send(&mut client, upload(&scribe.origin))["error"], CANCELED);
    }

    #[test]
    fn the_request_reaches_scribe_with_the_video_audio_and_title() {
        let scribe = FakeScribe::start(r#"{"job_id":5,"status":"queued"}"#);
        let calls = Arc::new(AtomicUsize::new(0));
        let pages = Arc::new(Mutex::new(Vec::new()));
        let mut client = window(&calls, &pages);
        let plan = send(&mut client, prepare(&scribe.origin));
        assert_eq!(
            plan,
            json!({"origin":scribe.origin, "start":0.0, "end":754.0})
        );
        assert_eq!(scribe.requests(), 0, "review is offline");
        assert_eq!(
            send(&mut client, json!({"action":"extract"})),
            json!({"ready":true})
        );
        assert_eq!(
            pages.lock().unwrap().as_slice(),
            ["https://www.youtube.com/watch?v=dQw4w9WgXcQ"],
            "only the canonical single-video page reaches the extractor"
        );
        let reply = send(&mut client, upload(&scribe.origin));
        assert_eq!(
            reply,
            json!({"job":5, "status":"queued", "transcript":null})
        );

        let received = scribe.received.lock().unwrap();
        assert_eq!(received.len(), 1);
        let request = &received[0];
        assert_eq!(request.line, "POST /jobs/upload HTTP/1.1");
        assert!(
            request
                .headers
                .to_ascii_lowercase()
                .contains("authorization: bearer fixture")
        );
        assert!(!request.headers.to_ascii_lowercase().contains("cookie"));
        let body = String::from_utf8_lossy(&request.body);
        assert!(body.contains("filename=\"A Talk Part 1 2.m4a\""), "{body}");
        assert!(
            request
                .body
                .windows(AUDIO.len())
                .any(|window| window == AUDIO),
            "the fetched audio is the uploaded file"
        );
        assert!(
            !body.contains("youtube.com"),
            "the page never reaches Scribe"
        );
        drop(received);

        // The plan is single use: a second upload needs a new review.
        assert_eq!(
            send(&mut client, upload(&scribe.origin))["error"],
            "Review the audio and Scribe destination before sending."
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    const VIDEO: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";

    #[test]
    fn a_video_that_was_sent_is_not_sent_again_after_the_window_and_the_player_are_gone() {
        let folder = tempfile::tempdir().unwrap();
        let scribe = FakeScribe::start(r#"{"job_id":5,"status":"queued"}"#);
        let calls = Arc::new(AtomicUsize::new(0));
        let open = || {
            let mut client = window(&calls, &Arc::default());
            client.remember_in(folder.path());
            client
        };
        let mut first = open();
        send(&mut first, prepare(&scribe.origin));
        send(&mut first, json!({"action":"extract"}));
        let reply = send(&mut first, upload(&scribe.origin));
        assert_eq!(
            (&reply["job"], &reply["remembered"]),
            (&json!(5), &json!(true))
        );
        drop(first);

        let mut again = open();
        let known = send(&mut again, prepare(&scribe.origin));
        assert_eq!(known, json!({"known":5,"ready":false,"lasting":false}));
        assert!(send(&mut again, json!({"action":"extract"}))["error"].is_string());
        assert_eq!((scribe.requests(), calls.load(Ordering::SeqCst)), (1, 1));

        // Two windows that were both ready to send: the second one finds the job of the first.
        let jobs = ScribeJobs::new(folder.path());
        jobs.forget(VIDEO).unwrap();
        let mut late = open();
        send(&mut late, prepare(&scribe.origin));
        send(&mut late, json!({"action":"extract"}));
        jobs.sent(VIDEO, &scribe.origin, 6).unwrap();
        assert_eq!(
            send(&mut late, upload(&scribe.origin))["error"],
            ALREADY_SENT
        );
        assert_eq!(scribe.requests(), 1);

        // Scribe gave up on it. Then the viewer may send it again.
        jobs.finished(&jobs.of(VIDEO).unwrap(), Err(Reason::Silent))
            .unwrap();
        // It is told first. Another try is paid for again.
        let told = send(&mut open(), prepare(&scribe.origin));
        assert_eq!(told["doubt"], "failed");
        let message = told["message"].as_str().unwrap();
        assert!(message.contains("no speech in this video") && message.contains("cost money"));
        let mut again = prepare(&scribe.origin);
        again["again"] = json!(true);
        assert_eq!(send(&mut open(), again)["origin"], scribe.origin);
        // A private session neither learns of the job nor leaves one.
        jobs.sent(VIDEO, &scribe.origin, 6).unwrap();
        let mut private = prepare(&scribe.origin);
        private["private"] = json!(true);
        assert_eq!(send(&mut open(), private), json!({"error":PROTECTED}));
    }

    #[test]
    fn scribe_preview_requests_word_timing() {
        let scribe = FakeScribe::answering(
            "200 OK",
            r#"{"transcript_id":9,"segments":[{"start":1.0,"end":2.0,"text":"Hello"}]}"#,
            || {},
        );
        let request = json!({"action":"fetch","jellyfin":true,"private":false,
            "server":scribe.origin,"token":"fixture","reference":"9"});
        PLAIN_HTTP.with(|allowed| allowed.set(true));
        let reply = SubtitleServices::default().request(request.to_string().as_bytes());
        PLAIN_HTTP.with(|allowed| allowed.set(false));
        assert_eq!(reply["count"], 1, "{reply}");
        let received = scribe.received.lock().unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(
            received[0].line,
            "GET /transcripts/9/segments.json?include=words HTTP/1.1"
        );
    }

    #[test]
    fn the_text_of_a_remembered_job_comes_later_and_a_lost_server_costs_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        let ask = |server: &str| {
            jobs.sent(VIDEO, server, 5).unwrap();
            PLAIN_HTTP.with(|allowed| allowed.set(true));
            let state = follow(
                &jobs,
                &jobs.at(VIDEO, server).unwrap(),
                "fixture",
                None,
                &AtomicBool::new(false),
            );
            PLAIN_HTTP.with(|allowed| allowed.set(false));
            (state, jobs.at(VIDEO, server).unwrap().state)
        };
        let at = |status, reply| FakeScribe::answering(status, reply, || {});
        let running = at("200 OK", r#"{"job_id":5,"status":"transcribing"}"#);
        assert_eq!(ask(&running.origin), (Ok(State::Waiting), State::Waiting));
        let down = at("503 Unavailable", "{}");
        assert_eq!(ask(&down.origin).1, State::Waiting);
        assert!(ask(&down.origin).0.is_err());
        // Another number is the job of somebody else.
        let other = at(
            "200 OK",
            r#"{"job_id":6,"status":"done","transcript":{"id":9}}"#,
        );
        assert_eq!(ask(&other.origin), (Err(BAD_REPLY), State::Waiting));
        let failed = at("200 OK", r#"{"job_id":5,"status":"failed"}"#);
        assert_eq!(ask(&failed.origin), (Ok(State::Failed), State::Failed));
        // One answer that reads as the job and as its transcript.
        let done = at(
            "200 OK",
            r#"{"job_id":5,"status":"done","transcript":{"id":9},"transcript_id":9,
                "segments":[{"start":1.0,"end":2.5,"text":"Hello there"}]}"#,
        );
        assert_eq!(ask(&done.origin), (Ok(State::Ready), State::Ready));
        let text = std::fs::read_to_string(jobs.text(VIDEO).unwrap()).unwrap();
        assert!(
            text.contains("00:00:01,000 --> 00:00:02,500") && text.contains("Hello there"),
            "{text}"
        );
        let lines = done.received.lock().unwrap();
        let lines: Vec<_> = lines.iter().map(|r| r.line.as_str()).collect();
        assert_eq!(
            lines,
            [
                "GET /jobs/5 HTTP/1.1",
                "GET /transcripts/9/segments.json?include=words HTTP/1.1"
            ]
        );
    }

    #[test]
    fn a_shell_follows_the_jobs_it_can_ask_about_and_finds_the_text_by_any_address_of_the_video() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        let scribe = FakeScribe::answering(
            "200 OK",
            r#"{"job_id":5,"status":"done","transcript":{"id":9},"transcript_id":9,
                "segments":[{"start":1.0,"end":2.5,"text":"Hello there"}]}"#,
            || {},
        );
        jobs.sent(VIDEO, &scribe.origin, 5).unwrap();
        let request = |mut ask: Value| {
            if ask.get("private").is_none() {
                ask["private"] = json!(false);
            }
            PLAIN_HTTP.with(|allowed| allowed.set(true));
            let reply = jobs_request(
                folder.path(),
                ask.to_string().as_bytes(),
                &AtomicBool::new(false),
            );
            PLAIN_HTTP.with(|allowed| allowed.set(false));
            reply
        };
        let of = json!({"action":"of","video":"https://youtu.be/dQw4w9WgXcQ?t=5"});
        assert_eq!(
            request(of.clone()),
            json!({"job":5,"state":"waiting","path":null,"transcript":null})
        );
        // Without a way in, or in a private session, the server is not asked.
        assert_eq!(request(json!({"action":"follow"})), json!({"waiting":1}));
        let mut private = json!({"action":"follow","private":true});
        assert_eq!(request(private.clone()), json!({"error":PROTECTED}));
        private["action"] = json!("of");
        private["video"] = json!(VIDEO);
        assert_eq!(request(private), json!({"error":PROTECTED}));
        assert_eq!(scribe.requests(), 0);

        // The address as the viewer typed it.
        let typed = format!(
            " {}/ ",
            scribe.origin.to_uppercase().replace("HTTP", "http")
        );
        let follow = json!({"action":"follow","tokens":{typed:"fixture"}});
        assert_eq!(request(follow.clone()), json!({"waiting":0}));
        let found = request(of);
        assert_eq!(found["state"], "ready");
        let text = std::fs::read_to_string(found["path"].as_str().unwrap()).unwrap();
        assert!(text.contains("Hello there"));
        request(follow);
        assert_eq!(
            scribe.requests(),
            2,
            "a finished job is not asked about again"
        );
        let other = json!({"action":"of","video":"https://www.youtube.com/watch?v=aqz-KE-bpKQ"});
        assert_eq!(request(other), json!({}));
    }

    /// A window that remembers in `folder` and is ready to upload.
    fn ready(folder: &Path, origin: &str) -> SubtitleServices {
        let mut client = window(&Arc::default(), &Arc::default());
        client.remember_in(folder);
        send(&mut client, prepare(origin));
        send(&mut client, json!({"action":"extract"}));
        client
    }

    #[test]
    fn a_lost_answer_is_told_and_only_a_choice_sends_the_video_again() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        for (status, lost) in [
            ("500 Error", true),
            ("504 Timeout", true),
            ("201 Created", true),
            ("403 Forbidden", false),
            ("413 Too Large", false),
        ] {
            // Also an answer that nobody can read.
            let scribe = FakeScribe::answering(status, "{}", || {});
            let reply = send(
                &mut ready(folder.path(), &scribe.origin),
                upload(&scribe.origin),
            );
            assert_eq!(reply["doubt"] == "unsure", lost, "{status} {reply}");
            assert_eq!(jobs.at(VIDEO, &scribe.origin).is_some(), lost, "{status}");
            assert_eq!(scribe.requests(), 1);
            if !lost {
                continue;
            }
            // Another window, or the player after a restart.
            let mut client = window(&Arc::default(), &Arc::default());
            client.remember_in(folder.path());
            assert_eq!(
                send(&mut client, prepare(&scribe.origin))["doubt"],
                "unsure"
            );
            assert!(send(&mut client, json!({"action":"extract"}))["error"].is_string());
            let mut again = prepare(&scribe.origin);
            again["again"] = json!(true);
            assert_eq!(send(&mut client, again)["origin"], scribe.origin);
            send(&mut client, json!({"action":"extract"}));
            send(&mut client, upload(&scribe.origin));
            assert_eq!(scribe.requests(), 2);
        }
    }

    #[test]
    fn the_trace_is_there_before_the_answer_and_a_stopped_upload_leaves_none() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        let (there, seen) = std::sync::mpsc::channel();
        let look = jobs.clone();
        let scribe = FakeScribe::answering(
            "201 Created",
            r#"{"job_id":5,"status":"queued"}"#,
            move || there.send(look.of(VIDEO).map(|job| job.state)).unwrap(),
        );
        let mut client = ready(folder.path(), &scribe.origin);
        let reply = send(&mut client, upload(&scribe.origin));
        assert_eq!(seen.recv().unwrap(), Some(State::Sending));
        assert_eq!(
            (&reply["remembered"], &reply["lasting"]),
            (&json!(true), &json!(false))
        );
        assert_eq!(jobs.waiting().len(), 1);

        jobs.forget(VIDEO).unwrap();
        // Nobody listens there: not a byte arrived.
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        let reply = send(&mut ready(folder.path(), &origin), upload(&origin));
        assert_eq!(reply, json!({"error":UNREACHABLE}));
        assert_eq!(jobs.of(VIDEO), None);
    }

    #[test]
    fn a_job_without_a_text_ends_with_a_reason_and_a_lost_connection_does_not_end_it() {
        let done = |segments: &str| {
            format!(
                r#"{{"job_id":5,"status":"done","transcript":{{"id":9}},"transcript_id":9,"segments":[{segments}]}}"#
            )
        };
        let backwards = r#"{"start":5.0,"end":6.0,"text":"b"},{"start":1.0,"end":2.0,"text":"a"}"#;
        for (status, reply, reason) in [
            ("200 OK", done(""), Some(Reason::Silent)),
            ("200 OK", done(backwards), Some(Reason::Timing)),
            (
                "200 OK",
                r#"{"job_id":5,"status":"failed"}"#.to_owned(),
                Some(Reason::Failed),
            ),
            ("401 Unauthorized", "{}".to_owned(), None),
            ("502 Bad Gateway", "{}".to_owned(), None),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let jobs = ScribeJobs::new(folder.path());
            let scribe = FakeScribe::answering(status, reply.leak(), || {});
            jobs.sent(VIDEO, &scribe.origin, 5).unwrap();
            let ask = json!({"action":"follow","private":false,"tokens":{&scribe.origin:"t"}});
            PLAIN_HTTP.with(|allowed| allowed.set(true));
            let told = jobs_request(
                folder.path(),
                ask.to_string().as_bytes(),
                &AtomicBool::new(false),
            );
            PLAIN_HTTP.with(|allowed| allowed.set(false));
            let job = jobs.of(VIDEO).unwrap();
            assert_eq!(job.reason, reason, "{status}");
            let Some(reason) = reason else {
                assert_eq!((job.state, &told["waiting"]), (State::Waiting, &json!(1)));
                let denied = status.starts_with("401");
                assert_eq!(
                    told["denied"][0]["server"] == scribe.origin,
                    denied,
                    "{told}"
                );
                continue;
            };
            assert_eq!(job.state, State::Failed);
            assert_eq!(told["waiting"], 0);
            assert_eq!(
                told["ended"][0]["message"],
                reason.message("a video you sent")
            );
            // The viewer is told before it is sent again.
            let mut client = window(&Arc::default(), &Arc::default());
            client.remember_in(folder.path());
            let told = send(&mut client, prepare(&scribe.origin));
            assert_eq!(told["doubt"], "failed");
        }
    }

    #[test]
    fn a_private_session_that_begins_meanwhile_stops_the_questions_and_the_writing() {
        const OTHER: &str = "https://www.youtube.com/watch?v=aqz-KE-bpKQ";
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        let stop = Arc::new(AtomicBool::new(false));
        let begins = Arc::clone(&stop);
        // It begins while Scribe answers the first question.
        let scribe =
            FakeScribe::answering("200 OK", r#"{"job_id":5,"status":"failed"}"#, move || {
                begins.store(true, Ordering::Release)
            });
        jobs.sent(VIDEO, &scribe.origin, 5).unwrap();
        jobs.sent(OTHER, &scribe.origin, 5).unwrap();
        let ask = json!({"action":"follow","private":false,"tokens":{&scribe.origin:"t"}});
        PLAIN_HTTP.with(|allowed| allowed.set(true));
        let reply = jobs_request(folder.path(), ask.to_string().as_bytes(), &stop);
        PLAIN_HTTP.with(|allowed| allowed.set(false));
        assert_eq!(reply, json!({"error":PROTECTED}));
        assert_eq!((scribe.requests(), jobs.waiting().len()), (1, 2));
        // Removing works in a private session too.
        let clear = json!({"action":"clear","private":true}).to_string();
        assert_eq!(
            jobs_request(folder.path(), clear.as_bytes(), &stop),
            json!({})
        );
        assert_eq!(jobs.of(VIDEO), None);
    }

    #[test]
    fn a_player_that_was_closed_for_a_week_asks_before_it_doubts() {
        const WEEK: u64 = 7 * 24 * 60 * 60 + 1;
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        let ask = |origin: &str| {
            let ask = json!({"action":"follow","private":false,"tokens":{origin:"t"}});
            PLAIN_HTTP.with(|allowed| allowed.set(true));
            let bytes = ask.to_string();
            let reply = jobs_request(folder.path(), bytes.as_bytes(), &AtomicBool::new(false));
            PLAIN_HTTP.with(|allowed| allowed.set(false));
            reply
        };
        let check = |origin: &str| {
            let mut client = window(&Arc::default(), &Arc::default());
            client.remember_in(folder.path());
            send(&mut client, prepare(origin))
        };
        // Finished on the first day, and nobody was there to ask.
        let done = FakeScribe::answering(
            "200 OK",
            r#"{"job_id":5,"status":"done","transcript":{"id":9},"transcript_id":9,
                "segments":[{"start":1.0,"end":2.5,"text":"Hello there"}]}"#,
            || {},
        );
        jobs.sent(VIDEO, &done.origin, 5).unwrap();
        jobs.age(WEEK);
        assert_eq!(
            check(&done.origin)["known"],
            5,
            "no doubt, and no second payment"
        );
        assert_eq!(ask(&done.origin), json!({"waiting":0}));
        let job = jobs.of(VIDEO).unwrap();
        assert_eq!((job.state, job.transcript), (State::Ready, Some(9)));

        // Scribe itself says that it is still not done.
        let slow =
            FakeScribe::answering("200 OK", r#"{"job_id":5,"status":"transcribing"}"#, || {});
        jobs.forget(VIDEO).unwrap();
        jobs.sent(VIDEO, &slow.origin, 5).unwrap();
        jobs.age(WEEK);
        assert_eq!(ask(&slow.origin), json!({"waiting":1}));
        let told = check(&slow.origin);
        assert_eq!(told["doubt"], "silent");
        assert!(told["message"].as_str().unwrap().contains("job 5"));
        // The doubt ends nothing: Scribe is asked again after an hour, and the text comes.
        ask(&slow.origin);
        assert_eq!(slow.requests(), 1, "not every few seconds");
        jobs.age(60 * 60);
        ask(&slow.origin);
        assert_eq!(slow.requests(), 2);
        jobs.age(60 * 60);
        jobs.edit(|job| job.server.clone_from(&done.origin));
        assert_eq!(ask(&done.origin), json!({"waiting":0}));
        assert_eq!(check(&done.origin)["ready"], true);
    }

    #[test]
    fn a_token_of_another_account_does_not_end_a_job() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        let scribe = FakeScribe::answering("404 Not Found", "{}", || {});
        let ask = || {
            let ask = json!({"action":"follow","private":false,"tokens":{&scribe.origin:"t"}});
            PLAIN_HTTP.with(|allowed| allowed.set(true));
            let bytes = ask.to_string();
            let reply = jobs_request(folder.path(), bytes.as_bytes(), &AtomicBool::new(false));
            PLAIN_HTTP.with(|allowed| allowed.set(false));
            assert_eq!(reply, json!({"waiting":1}));
        };
        let of = json!({"action":"of","private":false,"video":VIDEO}).to_string();
        let look = || jobs_request(folder.path(), of.as_bytes(), &AtomicBool::new(false));

        // Taken from the trusted network, and asked about with a token from elsewhere.
        jobs.sent(VIDEO, &scribe.origin, 5).unwrap();
        jobs.edit(|job| job.trusted = true);
        for _ in 0..3 {
            ask();
            jobs.age(120);
        }
        assert_eq!(
            (&look()["state"], &look()["doubt"]),
            (&json!("waiting"), &Value::Null)
        );

        // Sent with a token. Nobody knows whether it is the same one now: a question, no end.
        jobs.edit(|job| job.trusted = false);
        ask();
        jobs.age(120);
        ask();
        assert_eq!(
            (&look()["state"], &look()["doubt"]),
            (&json!("waiting"), &json!("missing"))
        );
        // Another token is tried without paying again.
        let mut client = window(&Arc::default(), &Arc::default());
        client.remember_in(folder.path());
        assert_eq!(send(&mut client, prepare(&scribe.origin))["known"], 5);
        assert_eq!(jobs.due().len(), 1);
    }

    #[test]
    fn the_other_way_is_tried_when_one_does_not_find_the_job() {
        let home = Some(std::net::Ipv4Addr::new(192, 168, 0, 8));
        let ways = [Some(("token", None)), Some(("", home))];
        for first in [MISSING, DENIED, UNREACHABLE] {
            let mut asked = Vec::new();
            let answer = by_any_way(ways, |way| {
                asked.push(way);
                if way.1.is_some() {
                    Ok(State::Ready)
                } else {
                    Err(first)
                }
            });
            assert_eq!((answer, asked.len()), (Ok(State::Ready), 2), "{first}");
        }
        // The first answer is enough.
        let mut asked = 0;
        let answer = by_any_way(ways, |_| {
            asked += 1;
            Ok(State::Waiting)
        });
        assert_eq!((answer, asked), (Ok(State::Waiting), 1));
        // Nobody knows: what each way said, and which one it was.
        let answer = by_any_way(ways, |way| {
            Err(if way.1.is_some() { LAN_DENIED } else { MISSING })
        });
        assert_eq!(answer, Err(vec![(false, MISSING), (true, LAN_DENIED)]));
    }

    #[test]
    fn a_server_that_does_not_answer_is_asked_once_in_a_round() {
        const OTHER: &str = "https://www.youtube.com/watch?v=aqz-KE-bpKQ";
        let folder = tempfile::tempdir().unwrap();
        let jobs = ScribeJobs::new(folder.path());
        let scribe = FakeScribe::answering("401 Unauthorized", "{}", || {});
        jobs.sent(VIDEO, &scribe.origin, 5).unwrap();
        jobs.sent(OTHER, &scribe.origin, 6).unwrap();
        let ask = json!({"action":"follow","private":false,"tokens":{&scribe.origin:"t"}});
        PLAIN_HTTP.with(|allowed| allowed.set(true));
        let bytes = ask.to_string();
        let reply = jobs_request(folder.path(), bytes.as_bytes(), &AtomicBool::new(false));
        PLAIN_HTTP.with(|allowed| allowed.set(false));
        assert_eq!(scribe.requests(), 1);
        assert_eq!(reply["denied"].as_array().unwrap().len(), 1, "{reply}");
        assert_eq!(reply["denied"][0]["message"], DENIED);
    }

    #[test]
    fn nothing_leaves_when_it_cannot_be_written_down() {
        let folder = tempfile::tempdir().unwrap();
        let settings = folder.path().join("settings");
        let scribe = FakeScribe::start(r#"{"job_id":5,"status":"queued"}"#);
        let mut client = ready(&settings, &scribe.origin);
        // The settings cannot be written any more.
        std::fs::write(&settings, "").unwrap();
        let reply = send(&mut client, upload(&scribe.origin));
        assert_eq!(reply, json!({"error":NOT_KEPT}));
        assert_eq!(scribe.requests(), 0);
        let mut client = window(&Arc::default(), &Arc::default());
        client.remember_in(&settings);
        assert_eq!(
            send(&mut client, prepare(&scribe.origin)),
            json!({"error":NOT_KEPT})
        );
    }

    #[test]
    fn a_private_session_sends_nothing_and_fetches_no_audio() {
        let scribe = FakeScribe::start(r#"{"job_id":5,"status":"queued"}"#);
        let calls = Arc::new(AtomicUsize::new(0));
        let pages = Arc::new(Mutex::new(Vec::new()));
        let mut client = window(&calls, &pages);
        let mut private = prepare(&scribe.origin);
        private["private"] = json!(true);
        assert_eq!(send(&mut client, private)["error"], PROTECTED);
        // Even an armed plan does not survive a private request.
        send(&mut client, prepare(&scribe.origin));
        assert_eq!(
            send(&mut client, json!({"action":"extract", "private":true}))["error"],
            PROTECTED
        );
        let mut private_upload = upload(&scribe.origin);
        private_upload["private"] = json!(true);
        assert_eq!(send(&mut client, private_upload)["error"], PROTECTED);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(scribe.requests(), 0);
    }

    #[test]
    fn an_unconfigured_route_reports_the_error_before_any_fetch() {
        let calls = Arc::new(AtomicUsize::new(0));
        let pages = Arc::new(Mutex::new(Vec::new()));
        let mut client = window(&calls, &pages);
        let mut no_server = prepare("");
        no_server["token"] = json!("");
        assert_eq!(send(&mut client, no_server)["error"], SERVER);
        let mut no_token = prepare("https://scribe.example.invalid");
        no_token["token"] = json!("");
        assert_eq!(
            send(&mut client, no_token)["error"],
            "Enter a Scribe access token for this server."
        );
        assert_eq!(
            send(&mut client, json!({"action":"extract"}))["error"],
            INVALID
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        // An unreachable service is a clear error, not a hang or a job.
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        send(&mut client, prepare(&origin));
        send(&mut client, json!({"action":"extract"}));
        assert_eq!(
            send(&mut client, upload(&origin))["error"],
            "Could not reach Scribe. Check the server and connection."
        );
    }

    #[test]
    fn cancel_during_the_fetch_or_before_the_upload_sends_nothing() {
        let scribe = FakeScribe::start(r#"{"job_id":5,"status":"queued"}"#);
        // Cancel while the audio is being fetched.
        let mut client = SubtitleServices::for_youtube(
            PAGE,
            "A Talk",
            Box::new(|_, staging, cancel| {
                let file = staging.join("audio.m4a");
                std::fs::write(&file, AUDIO).unwrap();
                cancel.store(true, Ordering::Release);
                Ok(file)
            }),
        )
        .unwrap();
        send(&mut client, prepare(&scribe.origin));
        assert_eq!(
            send(&mut client, json!({"action":"extract"}))["error"],
            CANCELED
        );
        assert_eq!(
            send(&mut client, upload(&scribe.origin))["error"],
            "Review the audio and Scribe destination before sending."
        );
        // Cancel after the fetch stops the upload.
        let calls = Arc::new(AtomicUsize::new(0));
        let pages = Arc::new(Mutex::new(Vec::new()));
        let mut client = window(&calls, &pages);
        send(&mut client, prepare(&scribe.origin));
        assert_eq!(
            send(&mut client, json!({"action":"extract"})),
            json!({"ready":true})
        );
        client.cancel_flag().store(true, Ordering::Release);
        assert_eq!(send(&mut client, upload(&scribe.origin))["error"], CANCELED);
        assert_eq!(
            scribe.requests(),
            0,
            "a canceled transcription never reaches Scribe"
        );
        // A new review clears the earlier Cancel, so the same window can send again.
        send(&mut client, prepare(&scribe.origin));
        send(&mut client, json!({"action":"extract"}));
        assert_eq!(send(&mut client, upload(&scribe.origin))["job"], 5);
        assert_eq!(scribe.requests(), 1);
    }

    #[test]
    fn youtube_windows_accept_only_their_own_source_and_scribe_actions() {
        let calls = Arc::new(AtomicUsize::new(0));
        let pages = Arc::new(Mutex::new(Vec::new()));
        assert!(
            SubtitleServices::for_youtube(
                "https://www.youtube.com/playlist?list=PL0123456789",
                "A",
                fixture_audio(&calls, &pages)
            )
            .is_none()
        );
        assert!(
            SubtitleServices::for_youtube(
                "https://video.example.test/a.mp4",
                "A",
                fixture_audio(&calls, &pages)
            )
            .is_none()
        );
        let mut client = window(&calls, &pages);
        for action in [
            json!({"action":"find", "title":"A", "language":"eng"}),
            json!({"action":"suggest"}),
            json!({"action":"download", "id":"x"}),
        ] {
            assert_eq!(send(&mut client, action)["error"], INVALID);
        }
        let mut jellyfin = prepare("https://scribe.example.invalid");
        jellyfin["jellyfin"] = json!(true);
        assert_eq!(send(&mut client, jellyfin)["error"], INVALID);
        let mut other = SubtitleServices::default();
        let request = json!({"action":"extract", "youtube":true, "private":false});
        assert_eq!(
            other.request(request.to_string().as_bytes())["error"],
            INVALID
        );
        assert_eq!(
            send(
                &mut client,
                json!({"action":"prepare", "server":"https://scribe.example.invalid", "token":"fixture", "start":"0", "end":"0", "duration":20_000.0})
            )["error"],
            LENGTH
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn upload_names_keep_only_a_public_title() {
        assert_eq!(
            upload_name("Lecture 4: \"Rust\" / Q&A"),
            "Lecture 4 Rust Q&A"
        );
        assert_eq!(upload_name("שלום עולם"), "שלום עולם");
        assert_eq!(upload_name("videoplayback"), "audio");
        assert_eq!(
            upload_name("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            "audio"
        );
        assert_eq!(upload_name("a\r\nContent-Type: x"), "a Content-Type x");
        assert_eq!(upload_name(&"x".repeat(300)).chars().count(), 120);
    }
}
