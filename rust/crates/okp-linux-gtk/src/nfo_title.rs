use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;

use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NfoTitleResult {
    pub(crate) source_generation: u64,
    pub(crate) media_path: PathBuf,
    pub(crate) title: Option<String>,
}

/// Background NFO sidecar jobs. The shared core owns discovery, bounds, decoding,
/// parsing, and title precedence; this shell seam only schedules blocking local I/O and
/// projects completed results into the currently loaded source.
#[derive(Debug)]
pub(crate) struct NfoTitleJobs {
    sender: mpsc::Sender<NfoTitleResult>,
    receiver: mpsc::Receiver<NfoTitleResult>,
}

impl Default for NfoTitleJobs {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self { sender, receiver }
    }
}

impl NfoTitleJobs {
    pub(crate) fn resolve(&self, source_generation: u64, media_path: PathBuf) {
        let sender = self.sender.clone();
        thread::spawn(move || {
            let title =
                okp_core::nfo_metadata::read_sidecar(&media_path).map(|metadata| metadata.title);
            let _ = sender.send(NfoTitleResult {
                source_generation,
                media_path,
                title,
            });
        });
    }

    pub(crate) fn drain(&self) -> Vec<NfoTitleResult> {
        self.receiver.try_iter().collect()
    }

    #[cfg(test)]
    pub(crate) fn recv_timeout(&self, timeout: std::time::Duration) -> Option<NfoTitleResult> {
        self.receiver.recv_timeout(timeout).ok()
    }
}

/// Apply finished jobs only when both the source generation and local path still match.
/// A result for a file that was superseded by another file or a URL is ignored, so a
/// slow mount can never overwrite the new item's title.
pub(crate) fn apply_pending_nfo_titles(state: &Rc<RefCell<PlayerState>>) {
    let results = state.borrow().nfo_title_jobs.drain();
    if results.is_empty() {
        return;
    }

    let mut state = state.borrow_mut();
    for result in results {
        if nfo_result_matches(
            &result,
            state.source_generation,
            state.current_file.as_deref(),
        ) {
            state.current_nfo_title = okp_core::nfo_metadata::NfoTitleState::Resolved(result.title);
        }
    }
}

pub(crate) fn uses_direct_web_title(state: &PlayerState, url: &str) -> bool {
    state.current_file.is_none()
        && state.resolved_engine_url.is_none()
        && state.replay_engine_path.is_none()
        && okp_core::web_stream::uses_direct_title(url)
}

pub(crate) fn refresh_direct_web_title(state: &mut PlayerState) {
    if state.media_load_state != network_media::MediaLoadState::Playing
        || !state
            .current_url
            .as_deref()
            .is_some_and(|url| uses_direct_web_title(state, url))
    {
        return;
    }
    if let Some((entry, info)) = state.mpv.as_ref().and_then(Mpv::inspected_media_info) {
        remember_direct_web_title(state, entry, &info.title);
    }
}

fn remember_direct_web_title(state: &mut PlayerState, entry: i64, title: &str) {
    if state
        .current_engine_entry
        .is_none_or(|current| current == entry)
        && let Some(url) = state.current_url.as_deref()
        && let Some(title) = okp_core::web_stream::named_title(url, title)
    {
        state.direct_web_title = Some(title.to_owned());
    }
}

/// The current source title with portable precedence:
/// - For direct HTTP streams: playlist entry title, last observed media title, URL filename.
/// - For URLs: Jellyfin direct-play title, playlist entry title, resolved URL title,
///   then (when not playing a local replay-cache file) observed engine title, then
///   saved history title outside Private Session, then the URL display fallback.
/// - For local files: NFO sidecar title, observed engine title (including embedded
///   container metadata), then the filename display fallback.
pub(crate) fn current_media_title(state: &PlayerState) -> String {
    if let Some(url) = &state.current_url {
        if okp_core::jellyfin::is_direct_play(url)
            && let Some(title) = okp_core::jellyfin::direct_play_title(url)
        {
            return title;
        }
        let entry_title = state.playlist.entry_title(&PlaylistItem::Url(url.clone()));
        if uses_direct_web_title(state, url) {
            return okp_core::web_stream::direct_title(
                url,
                entry_title.as_deref(),
                state.direct_web_title.as_deref(),
            );
        }
        let is_youtube = okp_core::youtube_open::is_youtube_url(url);
        if let Some(title) = entry_title
            .as_deref()
            .filter(|title| !is_youtube || okp_core::youtube_access::is_saved_video_title(title))
        {
            return title.to_owned();
        }
        if let Some(title) = state
            .resolved_url_title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
        {
            return title.to_owned();
        }
        let engine_title = state
            .replay_engine_path
            .is_none()
            .then(|| {
                state
                    .mpv
                    .as_ref()
                    .and_then(Mpv::observed_media_info)
                    .map(|info| info.title)
            })
            .flatten()
            .filter(|title| !is_youtube || okp_core::youtube_access::is_video_title(title));
        let history_title = (!state.private_session)
            .then(|| state.history.saved_url_title(url))
            .flatten();
        let fallback = entry_title.unwrap_or_else(|| {
            if is_youtube && state.replay_engine_path.is_some() {
                "YouTube".to_owned()
            } else {
                current_source_display_name(state)
            }
        });
        return okp_core::nfo_metadata::display_title(
            None,
            engine_title.as_deref().or(history_title),
            &fallback,
        );
    }
    let engine_title = state
        .mpv
        .as_ref()
        .and_then(Mpv::observed_media_info)
        .map(|info| info.title);
    let fallback = current_source_display_name(state);
    okp_core::nfo_metadata::display_title(
        state.current_nfo_title.title(),
        engine_title.as_deref(),
        &fallback,
    )
}

pub(crate) fn playlist_item_title(state: &PlayerState, item: &PlaylistItem) -> String {
    if item.is_current(state.current_file.as_deref(), state.current_url.as_deref()) {
        current_media_title(state)
    } else {
        state
            .playlist
            .entry_title(item)
            .unwrap_or_else(|| item.display_name())
    }
}

fn current_source_display_name(state: &PlayerState) -> String {
    state
        .current_file
        .as_ref()
        .map(|path| PlaylistItem::Local(path.clone()).display_name())
        .or_else(|| {
            state
                .current_url
                .as_ref()
                .map(|url| PlaylistItem::Url(url.clone()).display_name())
        })
        .unwrap_or_default()
}

pub(crate) fn nfo_result_matches(
    result: &NfoTitleResult,
    source_generation: u64,
    current_file: Option<&Path>,
) -> bool {
    result.source_generation == source_generation
        && current_file == Some(result.media_path.as_path())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_http_title_hides_the_query_in_the_window_and_up_next() {
        let url = "https://example.test/film.mp4?abcdef";
        let item = PlaylistItem::Url(url.to_owned());
        let mut state = PlayerState {
            current_url: Some(url.to_owned()),
            current_engine_entry: Some(2),
            playlist: test_playlist(vec![item.clone()], Some(&item), false),
            ..PlayerState::default()
        };

        for (observed, expected) in [
            ("film.mp4?abcdef", "film.mp4"),
            ("What happened?", "What happened?"),
            ("film.mp4?abcdef", "What happened?"),
        ] {
            remember_direct_web_title(&mut state, 2, observed);
            assert_eq!(current_media_title(&state), expected);
            let queue = crate::panels::titled_queue(&state).unwrap();
            assert_eq!(queue.rows[0].title, expected);
        }
    }

    #[test]
    fn failed_http_media_keeps_the_title_in_the_window_and_up_next() {
        let url = "https://example.test/a/Film%20One.mp4?token=secret";
        let item = PlaylistItem::Url(url.to_owned());
        let mut state = PlayerState {
            current_url: Some(url.to_owned()),
            current_engine_entry: Some(2),
            playlist: test_playlist(vec![item.clone()], Some(&item), false),
            ..PlayerState::default()
        };
        crate::playback::set_private_session(&mut state, true);
        remember_direct_web_title(&mut state, 2, "Film One (restored)");
        remember_direct_web_title(&mut state, 1, "Previous film");
        remember_direct_web_title(&mut state, 2, url);
        state.media_load_state = network_media::MediaLoadState::Failed;
        assert_eq!(current_media_title(&state), "Film One (restored)");
        let queue = crate::panels::titled_queue(&state).unwrap();
        assert_eq!(queue.rows[0].title, "Film One (restored)");

        crate::playback::set_private_session(&mut state, false);
        assert_eq!(current_media_title(&state), "Film One.mp4");
        let queue = crate::panels::titled_queue(&state).unwrap();
        assert_eq!(queue.rows[0].title, "Film One.mp4");

        state
            .playlist
            .set_url_title(url.to_owned(), "Playlist title".to_owned());
        assert_eq!(current_media_title(&state), "Playlist title");
    }
}
