//! Read a YouTube playlist as a bounded list of video identities. No format
//! selection, stream probing, or playback of extractor-supplied URLs here.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use super::{ResolveControl, UrlResolveError, diagnose_resolve_error};
use crate::playback_failure::PlaybackFailureDiagnostic;
use crate::{media_download, youtube_access};

/// Ask for one extra entry to detect a longer list even without playlist_count.
pub const MAX_ENTRIES: usize = 500;
const MAX_METADATA_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug)]
pub struct PlaylistPage(String);

#[derive(Debug)]
pub struct FlatPlaylist {
    /// What the author calls the playlist.
    pub title: Option<String>,
    pub entries: Vec<FlatEntry>,
    pub truncated: bool,
}

#[derive(Debug)]
pub struct FlatEntry {
    pub url: String,
    pub title: Option<String>,
}

impl PlaylistPage {
    #[must_use]
    pub fn into_url(self) -> String {
        self.0
    }

    /// Only an explicit playlist page expands. In particular, a shared
    /// watch?v=…&list=… link still opens just the chosen video.
    #[must_use]
    pub fn parse(url: &str) -> Option<Self> {
        media_download::validate_public_http_url(url).ok()?;
        let (_, rest) = url.split_once("://")?;
        let (page, query) = rest.split('#').next()?.split_once('?')?;
        let (host, path) = page.split_once('/')?;
        if !matches!(
            host.to_ascii_lowercase().as_str(),
            "music.youtube.com" | "www.youtube.com" | "youtube.com" | "m.youtube.com"
        ) || !matches!(path, "playlist" | "playlist/")
        {
            return None;
        }
        let mut ids = query
            .split('&')
            .filter_map(|pair| pair.strip_prefix("list="));
        let id = ids.next()?;
        if ids.next().is_some()
            || !(1..=128).contains(&id.len())
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return None;
        }
        Some(Self(format!("https://www.youtube.com/playlist?list={id}")))
    }

    pub fn extract(
        &self,
        executable: &Path,
        timeout: Duration,
        control: &ResolveControl,
    ) -> Result<FlatPlaylist, UrlResolveError> {
        let args = [
            "--ignore-config",
            "--flat-playlist",
            "--playlist-end",
            &(MAX_ENTRIES + 1).to_string(),
            "--skip-download",
            "--no-warnings",
            "--dump-single-json",
            "--socket-timeout",
            "10",
            "--",
            &self.0,
        ]
        .map(str::to_owned);
        let raw = run(executable, &args, timeout, control)?;
        parse_entries(&raw)
    }
}

#[cfg(not(windows))]
fn run(
    executable: &Path,
    args: &[String],
    timeout: Duration,
    control: &ResolveControl,
) -> Result<String, UrlResolveError> {
    super::run_yt_dlp(executable, args, timeout, control, MAX_METADATA_BYTES)
}

/// The single-file `yt-dlp.exe` unpacks itself into the temporary folder and cleans up
/// only when it ends by itself. With a folder of its own, a stopped run leaves nothing.
#[cfg(windows)]
fn run(
    executable: &Path,
    args: &[String],
    timeout: Duration,
    control: &ResolveControl,
) -> Result<String, UrlResolveError> {
    let temp = tempfile::tempdir().map_err(|error| UrlResolveError::Failed {
        detail: format!("yt-dlp could not be started: {error}"),
    })?;
    let folder = temp.path().as_os_str();
    let env = [("TEMP", folder), ("TMP", folder)];
    let result =
        super::run_yt_dlp_with_env(executable, args, timeout, control, MAX_METADATA_BYTES, &env);
    // Windows keeps the files of a stopped process until it is really gone.
    for _ in 0..20 {
        if std::fs::remove_dir_all(temp.path()).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    result
}

/// Avoid copying raw extractor errors (potentially including private URLs)
/// into the failure card. Retry still uses the canonical playlist page.
#[must_use]
pub fn diagnose(error: &UrlResolveError) -> PlaybackFailureDiagnostic {
    let mut diagnostic = diagnose_resolve_error(error);
    match error {
        UrlResolveError::NotPlayableMedia { .. } => {
            diagnostic.title = "No playable playlist entries".to_owned();
            diagnostic.message = "Check that the YouTube playlist is public or unlisted and contains available videos.".to_owned();
        }
        UrlResolveError::Failed { .. } | UrlResolveError::Unsupported { .. } => {
            diagnostic.title = "Could not read YouTube playlist".to_owned();
            diagnostic.message =
                "Check the playlist link and its visibility, then retry.".to_owned();
        }
        UrlResolveError::TimedOut => diagnostic.title = "Playlist lookup timed out".to_owned(),
        _ => {}
    }
    if matches!(
        error,
        UrlResolveError::NotPlayableMedia { .. }
            | UrlResolveError::Failed { .. }
            | UrlResolveError::Unsupported { .. }
    ) && let Some(reason) = error.reason()
    {
        diagnostic.message = super::with_extractor_reason(&diagnostic.message, &reason);
    }
    diagnostic.detail.clone_from(&diagnostic.message);
    diagnostic
}

fn parse_entries(raw: &str) -> Result<FlatPlaylist, UrlResolveError> {
    let invalid = || UrlResolveError::Failed {
        detail: "yt-dlp returned invalid YouTube playlist metadata.".to_owned(),
    };
    let root: Value = serde_json::from_str(raw).map_err(|_| invalid())?;
    let items = root
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    let entries: Vec<_> = items
        .iter()
        .take(MAX_ENTRIES)
        .filter_map(flat_entry)
        .collect();
    if entries.is_empty() {
        return Err(UrlResolveError::NotPlayableMedia {
            detail: "This YouTube playlist contains no available videos.".to_owned(),
        });
    }
    Ok(FlatPlaylist {
        title: root
            .get("title")
            .and_then(Value::as_str)
            .and_then(display_title),
        entries,
        truncated: items.len() > MAX_ENTRIES
            || root
                .get("playlist_count")
                .and_then(Value::as_u64)
                .is_some_and(|n| n > MAX_ENTRIES as u64),
    })
}

fn flat_entry(entry: &Value) -> Option<FlatEntry> {
    let title = entry.get("title").and_then(Value::as_str).map(str::trim);
    if matches!(
        title,
        Some("[Deleted video]" | "[Private video]" | "[Unavailable video]")
    ) || matches!(
        entry.get("live_status").and_then(Value::as_str),
        Some("is_upcoming")
    ) || !matches!(
        entry.get("availability").and_then(Value::as_str),
        None | Some("public" | "unlisted")
    ) || entry
        .get("ie_key")
        .and_then(Value::as_str)
        .is_some_and(|key| !key.eq_ignore_ascii_case("Youtube"))
    {
        return None;
    }
    // Construct the URL from an exact, validated video id. Never copy a
    // signed stream, a playlist query, or an unrelated URL into the queue.
    let id = entry.get("id").and_then(Value::as_str);
    let link = entry
        .get("url")
        .or_else(|| entry.get("webpage_url"))
        .and_then(Value::as_str);
    let linked_id = match link {
        Some(link) if Some(link) != id => {
            media_download::validate_public_http_url(link).ok()?;
            Some(youtube_access::youtube_video_id(link)?)
        }
        _ => None,
    };
    let id = id.or(linked_id.as_deref())?;
    if linked_id.as_deref().is_some_and(|linked| linked != id) {
        return None;
    }
    let url = format!("https://www.youtube.com/watch?v={id}");
    if youtube_access::youtube_video_id(&url).as_deref() != Some(id) {
        return None;
    }
    Some(FlatEntry {
        url,
        title: title.and_then(display_title),
    })
}

fn display_title(title: &str) -> Option<String> {
    let title = title.trim();
    (!title.is_empty() && !title.chars().any(char::is_control))
        .then(|| title.chars().take(512).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_explicit_youtube_playlists_expand_and_sharing_parameters_are_dropped() {
        for host in [
            "music.youtube.com",
            "www.youtube.com",
            "youtube.com",
            "M.YouTube.com",
        ] {
            let url = format!("https://{host}/playlist?si=discard&list=PL_A-123#fragment");
            assert_eq!(
                PlaylistPage::parse(&url).unwrap().into_url(),
                "https://www.youtube.com/playlist?list=PL_A-123"
            );
        }
        for url in [
            "https://music.youtube.com/watch?v=fixture0001&list=PL_A-123",
            "https://youtu.be/fixture0001?list=PL_A-123",
            "https://www.youtube.com/playlist?list=",
            "https://www.youtube.com/playlist?xlist=PL_A-123",
            "https://www.youtube.com/playlist?list=A&list=B",
            "https://www.youtube.com/playlist?list=PL%2fno",
            "https://www.youtube.com/playlist#?list=A",
            "https://youtube.com.invalid/playlist?list=A",
            "https://user@music.youtube.com/playlist?list=A",
            "smb://youtube.com/playlist?list=A",
        ] {
            assert!(PlaylistPage::parse(url).is_none(), "{url}");
        }
    }

    #[test]
    fn flat_entries_skip_unavailable_and_unsafe_links_and_preserve_repeats() {
        let raw = json!({"entries": [
            null, {}, {"id":"invalid id!"}, {"id":"fixture0001&list=A"},
            {"id":"fixture0001","ie_key":"YoutubeTab"},
            {"id":"fixture0001","availability":"private"},
            {"id":"fixture0001","title":"[Deleted video]"},
            {"id":"fixture0001","title":"[Private video]"},
            {"id":"fixture0001","live_status":"is_upcoming"},
            {"id":"fixture0001","url":"file:///test"},
            {"id":"fixture0001","url":"https://example.invalid/watch?v=fixture0001"},
            {"id":"fixture0001","url":"https://user@youtube.com/watch?v=fixture0001"},
            {"id":"fixture0001","url":"https://youtube.com/watch?v=fixture0002"},
            {"id":"fixture0001","title":" One ","availability":"unlisted","ie_key":"Youtube"},
            {"url":"https://youtu.be/fixture0002?si=discard","title":"bad\nlabel"},
            {"id":"fixture0001"}
        ]});
        let list = parse_entries(&raw.to_string()).unwrap();
        assert!(!list.truncated);
        assert_eq!(list.entries.len(), 3);
        assert_eq!(list.entries[0].title.as_deref(), Some("One"));
        assert_eq!(list.entries[1].title, None);
        assert_eq!(
            list.entries[0].url,
            "https://www.youtube.com/watch?v=fixture0001"
        );
        assert_eq!(
            list.entries[1].url,
            "https://www.youtube.com/watch?v=fixture0002"
        );
        assert_eq!(list.entries[2].url, list.entries[0].url);
    }

    #[test]
    fn the_playlist_keeps_its_own_title_when_it_can_be_shown() {
        let title = |title: Value| {
            let raw = json!({"title": title, "entries": [{"id":"fixture0001"}]});
            parse_entries(&raw.to_string()).unwrap().title
        };
        assert_eq!(
            title(json!(" Evening Transit ")),
            Some("Evening Transit".to_owned())
        );
        for unusable in [json!(null), json!(""), json!("two\nlines"), json!(7)] {
            assert_eq!(title(unusable), None);
        }
    }

    #[test]
    fn metadata_stops_at_the_limit_and_distinguishes_empty_from_malformed() {
        let entry = json!({"id":"fixture0001"});
        let raw = json!({"entries":vec![entry; MAX_ENTRIES + 1]});
        let list = parse_entries(&raw.to_string()).unwrap();
        assert!(list.truncated);
        assert_eq!(list.entries.len(), MAX_ENTRIES);
        assert!(matches!(
            parse_entries(r#"{"entries":[null,{}]}"#),
            Err(UrlResolveError::NotPlayableMedia { .. })
        ));
        for bad in ["", "{", "{}", r#"{"entries":true}"#] {
            assert!(matches!(
                parse_entries(bad),
                Err(UrlResolveError::Failed { .. })
            ));
        }
    }
}
