//! Speculative stream resolution for the next queued YouTube watch URL.

use okp_core::playlist::{Playlist, PlaylistItem};
use okp_core::player::PlaybackStatus;

/// The watch URL to resolve ahead of time, if any.
#[must_use]
pub(crate) fn upcoming_youtube_watch_url(
    status: PlaybackStatus,
    playlist: &Playlist,
    current_source: Option<&PlaylistItem>,
) -> Option<String> {
    if !matches!(status, PlaybackStatus::Playing | PlaybackStatus::Paused) {
        return None;
    }
    let upcoming = if playlist.auto_advance() {
        playlist.auto_advance_target()
    } else {
        playlist.peek_next()
    }?;
    let PlaylistItem::Url(url) = upcoming else {
        return None;
    };
    if okp_core::youtube_access::youtube_video_id(url).is_none() {
        return None;
    }
    if current_source == Some(upcoming) {
        return None;
    }
    Some(okp_core::url_start::url_identity(url))
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_core::playlist::{Playlist, PlaylistItem, RepeatMode};

    fn url(value: &str) -> PlaylistItem {
        PlaylistItem::Url(value.to_owned())
    }

    #[test]
    fn prefetch_target_follows_auto_advance_when_enabled() {
        let first = url("https://www.youtube.com/watch?v=fixture0001");
        let second = url("https://www.youtube.com/watch?v=fixture0002");
        let mut playlist = Playlist::from_items(vec![first.clone(), second.clone()], Some(&first), false);
        playlist.set_auto_advance(true);
        assert_eq!(
            upcoming_youtube_watch_url(PlaybackStatus::Playing, &playlist, Some(&first))
                .as_deref(),
            Some("https://www.youtube.com/watch?v=fixture0002")
        );
    }

    #[test]
    fn prefetch_target_uses_peek_next_when_auto_advance_is_off() {
        let first = url("https://www.youtube.com/watch?v=fixture0001");
        let second = url("https://www.youtube.com/watch?v=fixture0002");
        let mut playlist = Playlist::from_items(vec![first.clone(), second.clone()], Some(&first), false);
        playlist.set_auto_advance(false);
        assert_eq!(
            upcoming_youtube_watch_url(PlaybackStatus::Playing, &playlist, Some(&first))
                .as_deref(),
            Some("https://www.youtube.com/watch?v=fixture0002")
        );
    }

    #[test]
    fn repeat_one_does_not_prefetch_the_current_watch_url() {
        let only = url("https://www.youtube.com/watch?v=fixture0001");
        let mut playlist = Playlist::from_items(vec![only.clone()], Some(&only), false);
        playlist.set_repeat(RepeatMode::One);
        playlist.set_auto_advance(true);
        assert!(upcoming_youtube_watch_url(
            PlaybackStatus::Playing,
            &playlist,
            Some(&only)
        )
        .is_none());
    }

    #[test]
    fn idle_and_opening_states_do_not_prefetch() {
        let first = url("https://www.youtube.com/watch?v=fixture0001");
        let second = url("https://www.youtube.com/watch?v=fixture0002");
        let playlist = Playlist::from_items(vec![first.clone(), second], Some(&first), false);
        assert!(upcoming_youtube_watch_url(PlaybackStatus::Idle, &playlist, Some(&first)).is_none());
        assert!(
            upcoming_youtube_watch_url(PlaybackStatus::Opening, &playlist, Some(&first)).is_none()
        );
    }
}