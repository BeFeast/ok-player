//! The audio of one public YouTube video, fetched once for a transcription upload.
//!
//! This reuses the explicit-save downloader: the same isolated `yt-dlp` policy
//! (`--no-cookies`, no browser profile, no configuration files) and the same
//! public-on-demand checks. A shell may add the YouTube cookies the user chose in
//! Settings as a last step, as the replay cache does. Only an M4A audio stream is requested, so nothing
//! has to be transcoded and the video frames never reach the disk.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use okp_core::media_download::{
    DownloadContainer, DownloadJobId, DownloadPurpose, DownloadTarget, MediaDownloadEvent,
    MediaDownloadOutcome, MediaDownloadRequest,
};
use okp_core::youtube_access::{ExternalCookies, YoutubeVideo};

use crate::media_download::{MediaDownloadJob, youtube_cookie_args};

/// The selector asks for an M4A audio stream only. A video without one is refused
/// rather than transcoded.
pub const TRANSCRIPTION_AUDIO_FORMAT: &str = "bestaudio[ext=m4a]";
/// Four hours of YouTube AAC stays well below this.
pub const TRANSCRIPTION_AUDIO_MAX_BYTES: u64 = 256 * 1024 * 1024;

pub const AUDIO_CANCELED: &str = "Transcription canceled.";
const NO_TOOL: &str =
    "yt-dlp is required to fetch the audio of this video. Install yt-dlp and try again.";
const NOT_PUBLIC: &str = "Only a public YouTube video can be sent for transcription.";
const FAILED: &str = "Could not fetch the audio of this video. Try again later.";
const NO_M4A: &str = "This video has no M4A audio stream to send for transcription.";

/// The extractor and its JavaScript runtime options, taken from the session.
#[derive(Clone, Debug, Default)]
pub struct TranscriptionAudioTools {
    pub yt_dlp: Option<PathBuf>,
    pub js_runtime: Vec<String>,
    /// The user's YouTube cookies, used only when YouTube refuses the video without
    /// them. `None` keeps the fetch cookie-free.
    pub youtube_cookies: Option<ExternalCookies>,
}

impl TranscriptionAudioTools {
    /// Download the audio of `page` into `staging` and return the M4A file.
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
        let executable = self.yt_dlp.clone().ok_or(NO_TOOL)?;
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
                        MediaDownloadOutcome::Completed(media) if media.extension == "m4a" => {
                            Ok(media.path)
                        }
                        MediaDownloadOutcome::Completed(_) => Err(NO_M4A),
                        MediaDownloadOutcome::Cancelled => Err(AUDIO_CANCELED),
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
    use std::os::unix::fs::PermissionsExt;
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
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    const PAGE: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL0123456789";

    #[test]
    fn fetches_only_m4a_audio_of_the_canonical_page_without_cookies() {
        let root = TempDir::new().unwrap();
        let staging = root.path().join("staging");
        fs::create_dir(&staging).unwrap();
        let tools = TranscriptionAudioTools {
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
    fn refuses_non_m4a_output_missing_tool_and_non_video_pages() {
        let root = TempDir::new().unwrap();
        let staging = root.path().join("staging");
        fs::create_dir(&staging).unwrap();
        let webm = TranscriptionAudioTools {
            yt_dlp: Some(fake_yt_dlp(
                root.path(),
                r#"printf 'opus' > "$stage/audio.webm"
printf 'OKP-OUTPUT\t"%s"\n' "$stage/audio.webm""#,
            )),
            js_runtime: Vec::new(),
            youtube_cookies: None,
        };
        assert_eq!(
            webm.fetch(PAGE, &staging, &AtomicBool::new(false)),
            Err(NO_M4A)
        );
        let missing = TranscriptionAudioTools::default();
        assert_eq!(
            missing.fetch(PAGE, &staging, &AtomicBool::new(false)),
            Err(NO_TOOL)
        );
        assert_eq!(
            webm.fetch(
                "https://www.youtube.com/playlist?list=PL0123456789",
                &staging,
                &AtomicBool::new(false)
            ),
            Err(NOT_PUBLIC)
        );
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
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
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
