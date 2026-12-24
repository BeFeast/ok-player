//! A YouTube playlist page ([`okp_core::url_resolver::youtube_playlist`]) for a shell
//! that runs yt-dlp itself and has a queue of its own: the Windows shell (#1519). The
//! core decides what a playlist page is, which of its entries can play and how many are
//! read. The shell names the programs, best first, and resolves each video when it is
//! reached.

use crate::OkpPlaylistPreview;
use okp_core::extractor_error::ExtractorFailureClass;
use okp_core::url_resolver::youtube_playlist::{self, FlatPlaylist, PlaylistPage};
use okp_core::url_resolver::{ResolveControl, UrlResolveError};
use serde::{Deserialize, Serialize};
use std::ffi::{CStr, CString, c_char};
use std::path::PathBuf;
use std::ptr;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    url: String,
    /// The yt-dlp programs to use, the best first. They share the time.
    tools: Vec<PathBuf>,
    timeout_ms: u32,
}

#[derive(Serialize)]
struct Entry {
    url: String,
    title: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Failure {
    class: &'static str,
    title: String,
    message: String,
    /// What yt-dlp said, without private data.
    reason: Option<String>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Playlist {
        title: Option<String>,
        entries: Vec<Entry>,
        truncated: bool,
        limit: usize,
    },
    Failed {
        error: Failure,
    },
}

impl From<FlatPlaylist> for Reply {
    fn from(playlist: FlatPlaylist) -> Self {
        Self::Playlist {
            title: playlist.title,
            entries: playlist
                .entries
                .into_iter()
                .map(|entry| Entry {
                    url: entry.url,
                    title: entry.title,
                })
                .collect(),
            truncated: playlist.truncated,
            limit: youtube_playlist::MAX_ENTRIES,
        }
    }
}

impl From<UrlResolveError> for Reply {
    fn from(error: UrlResolveError) -> Self {
        let diagnostic = youtube_playlist::diagnose(&error);
        Self::Failed {
            error: Failure {
                class: error.failure_class().as_str(),
                title: diagnostic.title,
                message: diagnostic.message,
                reason: error.reason(),
            },
        }
    }
}

/// Whether the failure can be this copy's own: another one may do better.
fn another_may_do_better(error: &UrlResolveError) -> bool {
    matches!(
        error.failure_class(),
        ExtractorFailureClass::ToolMissing
            | ExtractorFailureClass::OutdatedExtractor
            | ExtractorFailureClass::Unsupported
            | ExtractorFailureClass::ExtractorError
    )
}

fn read(
    page: &PlaylistPage,
    tools: &[PathBuf],
    timeout: Duration,
    control: &ResolveControl,
) -> Result<FlatPlaylist, UrlResolveError> {
    let deadline = Instant::now() + timeout;
    let mut failure = UrlResolveError::ToolMissing;
    for tool in tools {
        let left = deadline.saturating_duration_since(Instant::now());
        match page.extract(tool, left, control) {
            Err(error) if another_may_do_better(&error) => failure = error,
            result => return result,
        }
    }
    Err(failure)
}

fn into_text(text: impl Into<Vec<u8>>) -> *mut c_char {
    CString::new(text).map_or(ptr::null_mut(), CString::into_raw)
}

/// The canonical address of a YouTube or YouTube Music playlist page. Null for every
/// other address, also for one video opened from a playlist (`watch?v=…&list=…`). This
/// asks nobody. Release the text with `okp_string_free`.
///
/// # Safety
/// `url` must be null or a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_youtube_playlist_page(url: *const c_char) -> *mut c_char {
    if url.is_null() {
        return ptr::null_mut();
    }
    unsafe { CStr::from_ptr(url) }
        .to_str()
        .ok()
        .and_then(PlaylistPage::parse)
        .map_or(ptr::null_mut(), |page| into_text(page.into_url()))
}

/// Read the videos of a playlist page. This runs yt-dlp and waits for it, so call it on
/// a worker. `lookup` is a new handle of `okp_playlist_preview_new`;
/// `okp_playlist_preview_cancel` ends the call.
///
/// `request` is a JSON object: `url`, the page; `tools`, the yt-dlp programs, best
/// first; `timeoutMs` for all of them together. The reply is `{"title", "entries":
/// [{"url", "title"}], "truncated", "limit"}`, or `{"error": {"class", "title",
/// "message", "reason"}}` with a text for the viewer. A title can be null. Null for a
/// request that is not valid and for a cancelled one. Never log the reply. Release it
/// with `okp_string_free`.
///
/// # Safety
/// `lookup` must be null or a live, single-use handle, and `request` null or a valid
/// NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_youtube_playlist_request(
    lookup: *const OkpPlaylistPreview,
    request: *const c_char,
) -> *mut c_char {
    let Some(lookup) = (unsafe { lookup.as_ref() }) else {
        return ptr::null_mut();
    };
    if request.is_null() {
        return ptr::null_mut();
    }
    let request = unsafe { CStr::from_ptr(request) }.to_bytes();
    let Ok(request) = serde_json::from_slice::<Request>(request) else {
        return ptr::null_mut();
    };
    let Some(page) = PlaylistPage::parse(&request.url) else {
        return ptr::null_mut();
    };
    let timeout = Duration::from_millis(request.timeout_ms.into());
    let result = read(&page, &request.tools, timeout, &lookup.0);
    if lookup.0.is_cancelled() {
        return ptr::null_mut();
    }
    let reply = result.map_or_else(Reply::from, Reply::from);
    serde_json::to_vec(&reply).map_or(ptr::null_mut(), into_text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        okp_playlist_preview_cancel, okp_playlist_preview_free, okp_playlist_preview_new,
        okp_string_free,
    };
    use serde_json::Value;

    fn taken(text: *mut c_char) -> Option<String> {
        (!text.is_null()).then(|| {
            let copy = unsafe { CStr::from_ptr(text) }.to_str().unwrap().to_owned();
            unsafe { okp_string_free(text) };
            copy
        })
    }

    fn ask(request: &str, cancelled: bool) -> Option<Value> {
        let request = CString::new(request).unwrap();
        unsafe {
            let lookup = okp_playlist_preview_new();
            if cancelled {
                okp_playlist_preview_cancel(lookup);
            }
            let reply = taken(okp_youtube_playlist_request(lookup, request.as_ptr()));
            okp_playlist_preview_free(lookup);
            reply.map(|reply| serde_json::from_str(&reply).unwrap())
        }
    }

    #[test]
    fn only_a_playlist_page_has_a_page_address() {
        let page = |url: &CStr| taken(unsafe { okp_youtube_playlist_page(url.as_ptr()) });
        for url in [
            c"https://music.youtube.com/playlist?si=x&list=PL_A-123",
            c"https://www.youtube.com/playlist?list=PL_A-123",
        ] {
            assert_eq!(
                page(url).as_deref(),
                Some("https://www.youtube.com/playlist?list=PL_A-123")
            );
        }
        for url in [
            c"https://www.youtube.com/watch?v=fixture0001&list=PL_A-123",
            c"https://example.com/playlist?list=PL_A-123",
            c"\xff",
        ] {
            assert_eq!(page(url), None);
        }
        assert!(unsafe { okp_youtube_playlist_page(ptr::null()) }.is_null());
    }

    #[test]
    fn invalid_and_cancelled_requests_have_no_reply_and_a_missing_tool_has_a_reason() {
        const URL: &str = r#""url":"https://www.youtube.com/playlist?list=PL1""#;
        for invalid in [
            "",
            "{}",
            r#"{"url":"https://example.com/","tools":[],"timeoutMs":1}"#,
        ] {
            assert_eq!(ask(invalid, false), None, "{invalid}");
        }
        let request = format!(r#"{{{URL},"tools":[],"timeoutMs":1000}}"#);
        assert_eq!(ask(&request, true), None);
        let reply = ask(&request, false).unwrap();
        assert_eq!(reply["error"]["class"], "tool-missing");
        assert!(unsafe { okp_youtube_playlist_request(ptr::null(), c"{}".as_ptr()) }.is_null());
    }

    #[cfg(unix)]
    mod with_a_script {
        use super::*;
        use serde_json::json;
        use std::fs;
        use std::path::Path;

        fn tool(folder: &Path, name: &str, script: &str) -> PathBuf {
            let path = folder.join(name);
            let script = format!(
                "#!/bin/sh\necho {name} >> '{}/calls'\n{script}\n",
                folder.display()
            );
            okp_test_fixtures::write_executable(&path, &script);
            path
        }

        fn lookup(tools: &[PathBuf]) -> Value {
            let request = json!({
                "url": "https://music.youtube.com/playlist?list=PL1",
                "tools": tools,
                "timeoutMs": 60_000,
            });
            ask(&request.to_string(), false).unwrap()
        }

        #[test]
        fn a_long_playlist_is_cut_at_the_limit_by_one_run_and_says_so() {
            let dir = tempfile::tempdir().unwrap();
            let entries: Vec<_> = (0..=youtube_playlist::MAX_ENTRIES)
                .map(|i| json!({"id": format!("fixture{i:04}"), "title": format!("Song {i}")}))
                .collect();
            let page = json!({"title": "Evening Transit", "entries": entries});
            fs::write(dir.path().join("page.json"), page.to_string()).unwrap();
            let script = format!("cat '{}/page.json'", dir.path().display());

            let reply = lookup(&[tool(dir.path(), "one", &script)]);

            assert_eq!(reply["title"], "Evening Transit");
            assert_eq!(reply["truncated"], true);
            assert_eq!(reply["limit"], youtube_playlist::MAX_ENTRIES);
            let entries = reply["entries"].as_array().unwrap();
            assert_eq!(entries.len(), youtube_playlist::MAX_ENTRIES);
            assert_eq!(
                entries[1],
                json!({"url": "https://www.youtube.com/watch?v=fixture0001", "title": "Song 1"})
            );
            let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
            assert_eq!(calls, "one\n");
        }

        #[test]
        fn a_copy_that_does_not_work_gives_way_and_a_verdict_does_not() {
            let dir = tempfile::tempdir().unwrap();
            let broken = tool(dir.path(), "broken", "exit 1");
            let good = tool(
                dir.path(),
                "good",
                r#"echo '{"entries":[{"id":"fixture0001"}]}'"#,
            );
            let missing = dir.path().join("missing");
            let reply = lookup(&[missing, broken.clone(), good.clone()]);
            assert_eq!(reply["entries"].as_array().unwrap().len(), 1, "{reply}");

            let empty = tool(dir.path(), "empty", r#"echo '{"entries":[]}'"#);
            let reply = lookup(&[empty, good]);
            assert_eq!(reply["error"]["class"], "unavailable");
            assert_eq!(reply["error"]["title"], "No playable playlist entries");

            let reply = lookup(&[broken]);
            assert_eq!(reply["error"]["title"], "Could not read YouTube playlist");
        }
    }
}
