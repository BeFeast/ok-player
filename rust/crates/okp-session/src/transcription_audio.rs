//! The audio of one public YouTube video, fetched once for a transcription upload.
//!
//! The player's own guest request comes first (`okp_core::youtube_audio`). It also says whether
//! the video is public. The spare for a public one is the explicit-save downloader: the same isolated `yt-dlp` policy
//! (`--no-cookies`, no browser profile, no configuration files) and the same
//! public-on-demand checks. A shell may add the YouTube cookies the user chose in
//! Settings as a last step, as the replay cache does. Only an audio stream is requested, so nothing
//! has to be transcoded and the video frames never reach the disk.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use okp_core::media_download::{
    DownloadContainer, DownloadJobId, DownloadPurpose, DownloadRejection, DownloadTarget,
    MediaDownloadEvent, MediaDownloadOutcome, MediaDownloadRequest,
};
use okp_core::youtube_access::{ExternalCookies, YoutubeVideo};
use okp_core::youtube_audio::NoAudio;

use crate::media_download::{MediaDownloadJob, youtube_cookie_args};

/// The selector asks for an audio stream only. A video without one is refused rather than
/// transcoded. Scribe takes both containers.
pub const TRANSCRIPTION_AUDIO_FORMAT: &str = "bestaudio[ext=m4a]/bestaudio[ext=webm]";
/// Four hours of YouTube AAC stays well below this.
pub const TRANSCRIPTION_AUDIO_MAX_BYTES: u64 = 256 * 1024 * 1024;

pub const AUDIO_CANCELED: &str = "Transcription canceled.";
const NO_TOOL: &str =
    "yt-dlp is required to fetch the audio of this video. Install yt-dlp and try again.";
const NOT_PUBLIC: &str = "Only a public YouTube video can be sent for transcription.";
const UNKNOWN: &str =
    "Could not read the page of this video on YouTube. Nothing was sent. Check the connection.";
const FAILED: &str = "YouTube did not give the audio of this video. Nothing was sent to Scribe. \
     You can try again now or later.";
const LIVE: &str = "This is a live stream, or one that has just ended. Try again when YouTube has the \
     whole video. Nothing was sent.";
const NO_AUDIO: &str = "This video has no audio stream to send for transcription.";

/// The first step: the sound of a public video, or why it did not come.
pub type DirectAudio =
    Arc<dyn Fn(&str, &Path, &AtomicBool) -> Result<PathBuf, NoAudio> + Send + Sync>;

/// The extractor and its JavaScript runtime options, taken from the session.
#[derive(Clone, Default)]
pub struct TranscriptionAudioTools {
    /// Without it only the extractor is asked, which cannot tell an unlisted video for sure.
    pub direct: Option<DirectAudio>,
    pub yt_dlp: Option<PathBuf>,
    pub js_runtime: Vec<String>,
    /// The user's YouTube cookies, used only when YouTube refuses the video without
    /// them. `None` keeps the fetch cookie-free.
    pub youtube_cookies: Option<ExternalCookies>,
}

impl TranscriptionAudioTools {
    /// The step for [`Self::direct`] of a running player.
    #[must_use]
    pub fn guest() -> Option<DirectAudio> {
        Some(Arc::new(okp_core::youtube_audio::fetch))
    }

    /// Download the audio of `page` into `staging` and return the file, M4A or WebM.
    /// `cancel` is polled while the download runs; once set the download stops.
    pub fn fetch(
        &self,
        page: &str,
        staging: &Path,
        cancel: &AtomicBool,
    ) -> Result<PathBuf, &'static str> {
        let page = YoutubeVideo::from_page(page, None, None)
            .ok_or(NOT_PUBLIC)?
            .page_url;
        if let Some(direct) = &self.direct {
            match direct(&page, staging, cancel) {
                Ok(audio) => return Ok(audio),
                Err(NoAudio::Canceled) => return Err(AUDIO_CANCELED),
                Err(NoAudio::NotPublic) => return Err(NOT_PUBLIC),
                Err(NoAudio::Unknown) => return Err(UNKNOWN),
                // It is public. The extractor may know another way to the sound.
                Err(NoAudio::Refused) => (),
            }
        }
        // Without the spare the refusal is the reason, not the missing tool.
        let absent = if self.direct.is_some() {
            FAILED
        } else {
            NO_TOOL
        };
        let executable = self.yt_dlp.clone().ok_or(absent)?;
        let target = DownloadTarget::new(staging, "audio").map_err(|_| FAILED)?;
        let mut request = MediaDownloadRequest::public_vod(
            page,
            target,
            DownloadPurpose::UserSave,
            DownloadContainer::Preserve,
            TRANSCRIPTION_AUDIO_MAX_BYTES,
        )
        .map_err(|_| NOT_PUBLIC)?;
        request.format_selector = Some(TRANSCRIPTION_AUDIO_FORMAT.to_owned());
        if cancel.load(Ordering::Acquire) {
            return Err(AUDIO_CANCELED);
        }
        let job = MediaDownloadJob::start_with_access(
            DownloadJobId(1),
            request,
            executable,
            self.js_runtime.clone(),
            youtube_cookie_args(self.youtube_cookies.as_ref()),
            Arc::new(|| {}),
        )
        .map_err(|_| FAILED)?;
        loop {
            for event in job.drain_events() {
                if let MediaDownloadEvent::Terminal { outcome, .. } = event {
                    return match outcome {
                        MediaDownloadOutcome::Completed(media)
                            if matches!(media.extension.as_str(), "m4a" | "webm") =>
                        {
                            Ok(media.path)
                        }
                        MediaDownloadOutcome::Completed(_) => Err(NO_AUDIO),
                        MediaDownloadOutcome::Cancelled => Err(AUDIO_CANCELED),
                        MediaDownloadOutcome::Rejected(DownloadRejection::LiveStream) => Err(LIVE),
                        MediaDownloadOutcome::Rejected(_) => Err(NOT_PUBLIC),
                        MediaDownloadOutcome::Failed { .. } => Err(FAILED),
                    };
                }
            }
            if cancel.load(Ordering::Acquire) {
                job.cancel();
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn fake_yt_dlp(root: &Path, download: &str) -> PathBuf {
        let path = root.join("yt-dlp");
        let log = root.join("arguments.txt");
        let body = format!(
            r#"#!/usr/bin/env bash
set -eu
printf '%s\n' "$@" >> '{log}'
for argument in "$@"; do
  if [ "$argument" = "--dump-single-json" ]; then
    printf '%s\n' '{{"_type":"video","id":"dQw4w9WgXcQ","availability":"public","is_live":false,"live_status":"not_live"}}'
    exit 0
  fi
done
stage=''
previous=''
for argument in "$@"; do
  if [ "$previous" = "--paths" ]; then stage="$argument"; fi
  previous="$argument"
done
{download}
"#,
            log = log.display()
        );
        okp_test_fixtures::write_executable(&path, body);
        path
    }

    const PAGE: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL0123456789";

    #[test]
    fn fetches_only_the_audio_of_the_canonical_page_without_cookies() {
        let root = TempDir::new().unwrap();
        let staging = root.path().join("staging");
        fs::create_dir(&staging).unwrap();
        let tools = TranscriptionAudioTools {
            direct: None,
            yt_dlp: Some(fake_yt_dlp(
                root.path(),
                r#"printf 'aac-bytes' > "$stage/audio.m4a"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/audio.m4a""#,
            )),
            js_runtime: Vec::new(),
            youtube_cookies: None,
        };
        let audio = tools
            .fetch(PAGE, &staging, &AtomicBool::new(false))
            .unwrap();
        assert_eq!(fs::read(&audio).unwrap(), b"aac-bytes");
        let arguments = fs::read_to_string(root.path().join("arguments.txt")).unwrap();
        let lines: Vec<&str> = arguments.lines().collect();
        assert!(lines.contains(&TRANSCRIPTION_AUDIO_FORMAT));
        assert!(lines.contains(&"--no-cookies"));
        assert!(lines.contains(&"--no-cookies-from-browser"));
        assert!(!lines.contains(&"--cookies"));
        assert!(lines.contains(&"https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        assert!(
            !arguments.contains("list="),
            "only the single video is fetched"
        );
    }

    #[test]
    fn refuses_other_output_missing_tool_and_non_video_pages() {
        let root = TempDir::new().unwrap();
        let staging = root.path().join("staging");
        fs::create_dir(&staging).unwrap();
        let film = TranscriptionAudioTools {
            direct: None,
            yt_dlp: Some(fake_yt_dlp(
                root.path(),
                r#"printf 'film' > "$stage/audio.mkv"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/audio.mkv""#,
            )),
            js_runtime: Vec::new(),
            youtube_cookies: None,
        };
        assert_eq!(
            film.fetch(PAGE, &staging, &AtomicBool::new(false)),
            Err(NO_AUDIO)
        );
        let missing = TranscriptionAudioTools::default();
        assert_eq!(
            missing.fetch(PAGE, &staging, &AtomicBool::new(false)),
            Err(NO_TOOL)
        );
        assert_eq!(
            film.fetch(
                "https://www.youtube.com/playlist?list=PL0123456789",
                &staging,
                &AtomicBool::new(false)
            ),
            Err(NOT_PUBLIC)
        );
    }

    #[test]
    fn the_guest_request_comes_first_and_only_a_public_video_reaches_the_extractor() {
        let root = TempDir::new().unwrap();
        let log = root.path().join("arguments.txt");
        let yt_dlp = fake_yt_dlp(
            root.path(),
            r#"printf 'spare' > "$stage/audio.webm"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/audio.webm""#,
        );
        let fetch = |answer: Result<&'static str, NoAudio>| {
            let staging = TempDir::new_in(root.path()).unwrap();
            let tools = TranscriptionAudioTools {
                direct: Some(Arc::new(move |page, folder, _| {
                    assert_eq!(page, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
                    let path = folder.join("audio.webm");
                    fs::write(&path, answer?).unwrap();
                    Ok(path)
                })),
                yt_dlp: Some(yt_dlp.clone()),
                ..TranscriptionAudioTools::default()
            };
            let audio = tools.fetch(PAGE, staging.path(), &AtomicBool::new(false));
            let asked = fs::remove_file(&log).is_ok();
            (audio.map(|path| fs::read_to_string(path).unwrap()), asked)
        };
        assert_eq!(fetch(Ok("sound")), (Ok("sound".to_owned()), false));
        for (answer, told) in [
            (NoAudio::NotPublic, NOT_PUBLIC),
            (NoAudio::Unknown, UNKNOWN),
            (NoAudio::Canceled, AUDIO_CANCELED),
        ] {
            assert_eq!(fetch(Err(answer)), (Err(told), false), "{answer:?}");
        }
        let alone = TranscriptionAudioTools {
            direct: Some(Arc::new(|_, _, _| Err(NoAudio::Refused))),
            ..TranscriptionAudioTools::default()
        };
        assert_eq!(
            alone.fetch(PAGE, root.path(), &AtomicBool::new(false)),
            Err(FAILED)
        );
        let spare = fetch(Err(NoAudio::Refused));
        assert_eq!(spare, (Ok("spare".to_owned()), true));
    }

    #[test]
    fn a_public_live_stream_is_not_called_private() {
        for status in ["is_live", "post_live"] {
            let root = TempDir::new().unwrap();
            let staging = root.path().join("staging");
            fs::create_dir(&staging).unwrap();
            let live = root.path().join("live");
            okp_test_fixtures::write_executable(
                &live,
                format!(
                    r#"#!/usr/bin/env bash
printf '%s\n' '{{"_type":"video","id":"dQw4w9WgXcQ","availability":"public","is_live":{},"live_status":"{status}"}}'
"#,
                    status == "is_live"
                ),
            );
            let tools = TranscriptionAudioTools {
                direct: Some(Arc::new(|_, _, _| Err(NoAudio::Refused))),
                yt_dlp: Some(live),
                ..TranscriptionAudioTools::default()
            };
            let result = tools.fetch(PAGE, &staging, &AtomicBool::new(false));
            assert_eq!(result, Err(LIVE), "{status}");
        }
    }

    /// YouTube's bot check: nothing answers without the cookies.
    fn bot_check_yt_dlp(root: &Path, availability: &str) -> PathBuf {
        let path = root.join("yt-dlp");
        let log = root.join("arguments.txt");
        let body = format!(
            r#"#!/usr/bin/env bash
set -eu
printf '%s ' "$@" >> '{log}'
printf '\n' >> '{log}'
case " $* " in *' --cookies '*) ;; *) exit 1 ;; esac
case " $* " in *' --dump-single-json '*)
  printf '%s\n' '{{"_type":"video","id":"dQw4w9WgXcQ","availability":{availability},"is_live":false}}'
  exit 0 ;;
esac
stage=''
previous=''
for argument in "$@"; do
  if [ "$previous" = "--paths" ]; then stage="$argument"; fi
  previous="$argument"
done
printf 'aac-bytes' > "$stage/audio.m4a"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/audio.m4a"
"#,
            log = log.display()
        );
        okp_test_fixtures::write_executable(&path, body);
        path
    }

    #[test]
    fn chosen_cookies_are_the_last_step_when_youtube_refuses_the_video_without_them() {
        let root = TempDir::new().unwrap();
        let staging = root.path().join("staging");
        fs::create_dir(&staging).unwrap();
        let cookies = root.path().join("cookies.txt");
        fs::write(&cookies, "# Netscape HTTP Cookie File\n").unwrap();
        let mut tools = TranscriptionAudioTools {
            direct: None,
            yt_dlp: Some(bot_check_yt_dlp(root.path(), r#""public""#)),
            js_runtime: Vec::new(),
            youtube_cookies: None,
        };
        let cancel = AtomicBool::new(false);
        assert_eq!(tools.fetch(PAGE, &staging, &cancel), Err(FAILED));

        let log = root.path().join("arguments.txt");
        fs::remove_file(&log).unwrap();
        tools.youtube_cookies = Some(ExternalCookies::File(cookies));
        let audio = tools.fetch(PAGE, &staging, &cancel).unwrap();
        assert_eq!(fs::read(audio).unwrap(), b"aac-bytes");
        let runs = fs::read_to_string(log).unwrap();
        assert!(
            !runs.lines().next().unwrap().contains("--cookies "),
            "the first attempt goes without the cookies"
        );
    }

    #[test]
    fn cookies_do_not_open_a_private_or_unknown_video_for_upload() {
        for availability in [r#""private""#, r#""subscriber_only""#, "null"] {
            cookies_refuse(availability);
        }
    }

    fn cookies_refuse(availability: &str) {
        let root = TempDir::new().unwrap();
        let staging = root.path().join("staging");
        fs::create_dir(&staging).unwrap();
        let cookies = root.path().join("cookies.txt");
        fs::write(&cookies, "# Netscape HTTP Cookie File\n").unwrap();
        let tools = TranscriptionAudioTools {
            direct: None,
            yt_dlp: Some(bot_check_yt_dlp(root.path(), availability)),
            js_runtime: Vec::new(),
            youtube_cookies: Some(ExternalCookies::File(cookies)),
        };
        assert_eq!(
            tools.fetch(PAGE, &staging, &AtomicBool::new(false)),
            Err(FAILED),
            "{availability}"
        );
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
    }

    #[test]
    fn cancel_stops_a_running_download() {
        let root = TempDir::new().unwrap();
        let staging = root.path().join("staging");
        fs::create_dir(&staging).unwrap();
        let tools = TranscriptionAudioTools {
            direct: None,
            yt_dlp: Some(fake_yt_dlp(root.path(), "sleep 600")),
            js_runtime: Vec::new(),
            youtube_cookies: None,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            flag.store(true, Ordering::Release);
        });
        let started = std::time::Instant::now();
        assert_eq!(tools.fetch(PAGE, &staging, &cancel), Err(AUDIO_CANCELED));
        assert!(started.elapsed() < crate::WAIT_LIMIT);
        canceller.join().unwrap();
    }
}
