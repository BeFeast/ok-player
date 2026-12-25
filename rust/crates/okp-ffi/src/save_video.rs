//! Save Video ([`okp_session::save_video`]) for a shell with an engine of its own: the
//! Windows shell (#1524). The coordinator decides what can be saved, checks the destination,
//! downloads next to it and publishes the finished file. The shell asks where to save, names
//! the tools and shows the progress. It needs no libmpv.

use okp_core::page_facts::{self, PageFacts};
use okp_core::save_export::address_has_credentials;
use okp_core::url_resolver;
use okp_core::youtube_access;
use okp_session::save_video::{
    PrepareInput, SaveVideoActionResult, SaveVideoEvent, SessionSaveVideo,
};
use serde::{Deserialize, Serialize};
use std::ffi::{CStr, CString, c_char};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex, PoisonError};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Prepare {
        url: String,
        title: Option<String>,
        live: bool,
        private: bool,
        /// Whether there is a `yt-dlp` to run.
        yt_dlp: bool,
    },
    Confirm {
        job_id: u64,
        path: String,
        yt_dlp: Option<PathBuf>,
        deno: Option<PathBuf>,
        ffmpeg: Option<PathBuf>,
    },
    Dismiss {
        job_id: u64,
    },
    Cancel {
        job_id: u64,
    },
    Poll {
        private: bool,
    },
    Close,
}

#[derive(Default, Serialize)]
struct Reply {
    result: Option<SaveVideoActionResult>,
    events: Vec<SaveVideoEvent>,
}

impl From<(SaveVideoActionResult, Vec<SaveVideoEvent>)> for Reply {
    fn from((result, events): (SaveVideoActionResult, Vec<SaveVideoEvent>)) -> Self {
        Self {
            result: Some(result),
            events,
        }
    }
}

fn perform(save: &mut SessionSaveVideo, request: Request) -> Reply {
    match request {
        Request::Prepare { url, .. } if address_has_credentials(&url) => Reply {
            result: Some(SaveVideoActionResult::Unavailable {
                message: "This video cannot be saved: its address contains a password or a token"
                    .to_owned(),
            }),
            ..Reply::default()
        },
        Request::Prepare {
            url,
            title,
            live,
            private,
            yt_dlp,
        } => {
            // The quality playback asks for.
            let format_selector = url_resolver::needs_yt_dlp(&url)
                .then(|| url_resolver::select_ytdl_format(&url, []));
            Reply {
                result: Some(save.prepare(PrepareInput {
                    original_url: url,
                    requested_title: title,
                    current_title: None,
                    history_title: None,
                    format_selector,
                    private_at_start: private,
                    is_live: live,
                    yt_dlp_available: yt_dlp,
                    acquired_replay: None,
                })),
                ..Reply::default()
            }
        }
        Request::Confirm {
            job_id,
            path,
            yt_dlp,
            deno,
            ffmpeg,
        } => {
            let js_runtime = deno
                .as_deref()
                .map_or_else(Vec::new, youtube_access::js_runtime_args);
            save.set_download_tools(js_runtime, ffmpeg);
            save.confirm_destination(job_id, path, yt_dlp).into()
        }
        Request::Dismiss { job_id } => save.dismiss_picker(job_id, None).into(),
        Request::Cancel { job_id } => save.cancel(Some(job_id)).into(),
        Request::Poll { private } => Reply {
            result: None,
            events: save.poll(private),
        },
        Request::Close => {
            save.shutdown();
            Reply::default()
        }
    }
}

/// The Save Video coordinator of one shell process.
pub struct OkpSaveVideo(Mutex<SessionSaveVideo>);

/// Open the coordinator and remove what an interrupted save left behind. It keeps
/// `saved-videos.json` in `directory`. Release it with `okp_save_video_free`.
///
/// # Safety
/// `directory` must be null or a valid NUL-terminated path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_save_video_new(
    directory: *const c_char,
    private_session: bool,
) -> *mut OkpSaveVideo {
    if directory.is_null() {
        return ptr::null_mut();
    }
    match unsafe { CStr::from_ptr(directory) }.to_str() {
        Ok(path) if !path.is_empty() => {
            Box::into_raw(Box::new(OkpSaveVideo(Mutex::new(
                SessionSaveVideo::new_with_privacy(
                    Some(PathBuf::from(path)),
                    private_session,
                    // The shell polls while a save runs.
                    Arc::new(|| {}),
                ),
            ))))
        }
        _ => ptr::null_mut(),
    }
}

/// Perform one step. `request` is a JSON object with `op`:
///
/// - `prepare` (`url`, `title`, `live`, `private`, `yt_dlp`): may this video be saved, and
///   under what name.
/// - `confirm` (`job_id`, `path`, and the paths `yt_dlp`, `deno`, `ffmpeg` or null): the
///   viewer chose a file; the download starts.
/// - `dismiss` (`job_id`): the viewer chose none.
/// - `cancel` (`job_id`): stop. The outcome comes with a later `poll`.
/// - `poll` (`private`): what happened since the last one.
/// - `close`: the player exits. Stops the download and waits until its files are gone.
///
/// The reply is `{"result", "events"}`: a `SaveVideoActionResult`, which is null for `poll`
/// and `close`, and a list of `SaveVideoEvent`. Null for a request that is not valid. No step
/// waits for the network, but all may wait for the disk. Never log a request or a reply.
/// Release a reply with `okp_string_free`.
///
/// # Safety
/// `handle` must be null or a live handle, not freed during the call. `request` must be null
/// or a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_save_video_request(
    handle: *const OkpSaveVideo,
    request: *const c_char,
) -> *mut c_char {
    let Some(handle) = (unsafe { handle.as_ref() }) else {
        return ptr::null_mut();
    };
    if request.is_null() {
        return ptr::null_mut();
    }
    let request = unsafe { CStr::from_ptr(request) }.to_bytes();
    let Ok(request) = serde_json::from_slice::<Request>(request) else {
        return ptr::null_mut();
    };
    let mut save = handle.0.lock().unwrap_or_else(PoisonError::into_inner);
    serde_json::to_string(&perform(&mut save, request))
        .ok()
        .and_then(|reply| CString::new(reply).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

/// Tell the core what the shell has read about the page of a video, so that a save writes its
/// chapters without asking the site again. `page` is a JSON object with `url` and what is known
/// of `title`, `channel`, `published` (`YYYY-MM-DD`), `description`, `thumbnail_url`, `chapters`
/// (a list of `start` in seconds and `title`) and `chapters_known`, which makes an empty list
/// mean that the video has none. Kept in memory only. False for a page that is not valid. Waits
/// for nothing.
///
/// # Safety
/// `page` must be null or a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_save_video_page(page: *const c_char) -> bool {
    #[derive(Deserialize)]
    struct Page {
        url: String,
        #[serde(flatten)]
        facts: PageFacts,
    }

    if page.is_null() {
        return false;
    }
    let page = unsafe { CStr::from_ptr(page) }.to_bytes();
    match serde_json::from_slice::<Page>(page) {
        Ok(Page { url, facts }) if !address_has_credentials(&url) => {
            page_facts::remember(&url, facts);
            true
        }
        _ => false,
    }
}

/// Release the coordinator. Stops a save that still runs. A null pointer is ignored.
///
/// # Safety
/// `handle` must be null or a handle from `okp_save_video_new` that no call still uses.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_save_video_free(handle: *mut OkpSaveVideo) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle) });
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::fs;
    use std::path::Path;
    use std::time::{Duration, Instant};

    const URL: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
    const PROBE: &str = r#"case " $* " in *" --dump-single-json "*)
  echo '{"_type":"video","id":"dQw4w9WgXcQ","is_live":false}'; exit 0 ;; esac
while [ $# -gt 0 ]; do [ "$1" = --paths ] && stage="$2"; shift; done"#;

    struct Save(*mut OkpSaveVideo);

    impl Save {
        fn open(directory: &Path) -> Self {
            let path = CString::new(directory.to_str().unwrap()).unwrap();
            Self(unsafe { okp_save_video_new(path.as_ptr(), false) })
        }

        fn ask(&self, request: Value) -> Value {
            let request = CString::new(request.to_string()).unwrap();
            let reply = unsafe { okp_save_video_request(self.0, request.as_ptr()) };
            assert!(!reply.is_null(), "refused {request:?}");
            let value =
                serde_json::from_slice(unsafe { CStr::from_ptr(reply) }.to_bytes()).unwrap();
            unsafe { crate::okp_string_free(reply) };
            value
        }

        fn prepare(&self, url: &str, live: bool) -> Value {
            let request = json!({"op": "prepare", "url": url, "title": "A film: part 1",
                "live": live, "private": false, "yt_dlp": true});
            self.ask(request)["result"].take()
        }

        fn confirm(&self, target: &Path, tool: &Path) -> Value {
            let request = json!({"op": "confirm", "job_id": 1, "path": target, "yt_dlp": tool,
                "deno": "/player/deno", "ffmpeg": "/player/ffmpeg"});
            self.ask(request)["result"].take()
        }

        /// The first event with this name.
        fn wait(&self, name: &str) -> Value {
            let deadline = Instant::now() + Duration::from_secs(40);
            loop {
                let reply = self.ask(json!({"op": "poll", "private": false}));
                for event in reply["events"].as_array().unwrap() {
                    if !event[name].is_null() {
                        return event[name].clone();
                    }
                }
                assert!(Instant::now() < deadline, "no {name}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    impl Drop for Save {
        fn drop(&mut self) {
            unsafe { okp_save_video_free(self.0) };
        }
    }

    fn tool(root: &Path, body: &str) -> PathBuf {
        let path = root.join("yt-dlp");
        okp_test_fixtures::write_executable(&path, format!("#!/bin/sh\n{body}\n"));
        path
    }

    fn names(directory: &Path) -> Vec<String> {
        let entries = fs::read_dir(directory).unwrap();
        entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn a_video_is_saved_with_the_players_tools_and_quality() {
        let root = tempfile::tempdir().unwrap();
        let videos = tempfile::tempdir().unwrap();
        let log = root.path().join("arguments");
        let tool = tool(
            root.path(),
            &format!(
                "printf '%s\\n' \"$@\" >> '{}'\n{PROBE}\nprintf film > \"$stage/media.mkv\"\nprintf 'OKP-OUTPUT\\t\"%s\"\\n' \"$stage/media.mkv\"",
                log.display()
            ),
        );
        let save = Save::open(root.path());

        let prepared = save.prepare(URL, false);
        assert_eq!(
            prepared["prepared"]["suggested_filename"],
            "A film part 1.mkv"
        );
        let target = videos.path().join("film.mkv");
        assert_eq!(save.confirm(&target, &tool)["started"]["job_id"], 1);
        assert_eq!(save.wait("saved")["path"], target.to_str().unwrap());

        assert_eq!(fs::read(&target).unwrap(), b"film");
        assert_eq!(names(videos.path()), ["film.mkv"]);
        let arguments = fs::read_to_string(log).unwrap();
        for expected in [
            "--js-runtimes\ndeno:/player/deno\n",
            "--ffmpeg-location\n/player/ffmpeg\n",
            "bestvideo[height<=1080]+bestaudio",
        ] {
            assert!(arguments.contains(expected), "{expected}");
        }
    }

    #[test]
    fn a_save_started_in_a_private_session_leaves_only_the_file() {
        for private in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let videos = tempfile::tempdir().unwrap();
            let tool = tool(
                root.path(),
                &format!(
                    "{PROBE}\nprintf film > \"$stage/media.mkv\"\nprintf 'OKP-OUTPUT\\t\"%s\"\\n' \"$stage/media.mkv\""
                ),
            );
            let save = Save::open(root.path());
            let request = json!({"op": "prepare", "url": URL, "title": "Film",
                "live": false, "private": private, "yt_dlp": true});
            save.ask(request);
            let target = videos.path().join("film.mkv");
            save.confirm(&target, &tool);

            // The session is public again when the video arrives.
            assert_eq!(save.wait("saved")["recorded_mapping"], !private);

            assert_eq!(fs::read(&target).unwrap(), b"film");
            assert_eq!(root.path().join("saved-videos.json").exists(), !private);
        }
    }

    #[test]
    fn a_canceled_or_closed_save_leaves_nothing() {
        for end in ["cancel", "close"] {
            let root = tempfile::tempdir().unwrap();
            let videos = tempfile::tempdir().unwrap();
            let tool = tool(
                root.path(),
                &format!("{PROBE}\nprintf part > \"$stage/media.mkv.part\"\nexec sleep 600"),
            );
            let save = Save::open(root.path());
            save.prepare(URL, false);
            save.confirm(&videos.path().join("film.mkv"), &tool);
            let deadline = Instant::now() + Duration::from_secs(40);
            while !names(videos.path())
                .iter()
                .any(|name| videos.path().join(name).join("media.mkv.part").exists())
            {
                assert!(Instant::now() < deadline, "the download did not start");
                std::thread::sleep(Duration::from_millis(10));
            }

            save.ask(json!({"op": end, "job_id": 1}));
            if end == "cancel" {
                save.wait("canceled");
            }

            assert!(names(videos.path()).is_empty(), "{end}");
        }
    }

    #[test]
    fn what_cannot_be_saved_is_refused_with_a_reason() {
        let root = tempfile::tempdir().unwrap();
        let save = Save::open(root.path());
        for (url, live, reason) in [
            (URL, true, "live streams"),
            ("https://viewer:pass@example.test/film", false, "password"),
            (
                "https://example.test/film?access_token=x",
                false,
                "a password or a token",
            ),
            ("okpjellyfin://film", false, "only HTTP and HTTPS"),
        ] {
            let result = save.prepare(url, live);
            let message = result["unavailable"]["message"].as_str().unwrap();
            assert!(message.contains(reason), "{message}");
        }
    }

    #[test]
    fn a_file_that_exists_is_not_replaced() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("film.mkv");
        fs::write(&target, b"mine").unwrap();
        let save = Save::open(root.path());
        save.prepare(URL, false);

        let result = save.confirm(&target, Path::new("/nowhere/yt-dlp"));

        assert_eq!(result["choose_again"]["required_extension"], "mkv");
        assert_eq!(fs::read(&target).unwrap(), b"mine");
    }

    #[test]
    fn a_page_the_shell_has_read_is_known_to_the_core() {
        let page = json!({"url": "https://www.youtube.com/watch?v=ffiPage0001&t=5s",
            "title": "A film", "channel": "A channel", "published": "2024-03-02",
            "description": null, "chapters_known": true,
            "chapters": [{"start": 0.0, "title": "One"}, {"start": 1.5, "title": null}]});
        let page = CString::new(page.to_string()).unwrap();

        assert!(unsafe { okp_save_video_page(page.as_ptr()) });

        let facts = page_facts::recall("https://youtu.be/ffiPage0001").unwrap();
        assert_eq!(facts.title.as_deref(), Some("A film"));
        assert_eq!(facts.channel.as_deref(), Some("A channel"));
        assert_eq!(facts.published.as_deref(), Some("2024-03-02"));
        assert_eq!(facts.description, None);
        let starts: Vec<f64> = facts.chapters.iter().map(|chapter| chapter.start).collect();
        assert_eq!(starts, [0.0, 1.5]);

        let secret = c"{\"url\":\"https://example.test/film?access_token=x\",\"title\":\"A\"}";
        for refused in [c"", c"{}", secret] {
            assert!(!unsafe { okp_save_video_page(refused.as_ptr()) });
        }
        assert!(!unsafe { okp_save_video_page(ptr::null()) });
        assert_eq!(
            page_facts::recall("https://example.test/film?access_token=x"),
            None
        );
    }

    #[test]
    fn invalid_input_is_refused() {
        unsafe {
            assert!(okp_save_video_new(ptr::null(), false).is_null());
            assert!(okp_save_video_request(ptr::null(), c"{}".as_ptr()).is_null());
            okp_save_video_free(ptr::null_mut());
        }
        let root = tempfile::tempdir().unwrap();
        let save = Save::open(root.path());
        for request in [c"", c"{}", c"{\"op\":\"delete\"}"] {
            assert!(unsafe { okp_save_video_request(save.0, request.as_ptr()) }.is_null());
        }
        assert!(unsafe { okp_save_video_request(save.0, ptr::null()) }.is_null());
    }
}
