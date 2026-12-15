//! Speculative stream resolution for the next queued YouTube watch URL (#1242).
//!
//! The policy lives here so every shell prefetches the same track: the
//! session's own state and the Linux GTK shell both call
//! [`queue_prefetch_target`] and hand the answer to
//! [`SessionUrlResolver::prefetch_queue`].

use okp_core::playlist::{Playlist, PlaylistItem};

use crate::replay_cache::SessionReplayCache;
use crate::url_resolve::SessionUrlResolver;

/// The watch URL the queue plays next, if it is a YouTube watch page other
/// than the current item. `media_active` is true while the current item plays
/// or is paused (not while it is still opening).
#[must_use]
pub fn upcoming_youtube_watch_url(
    media_active: bool,
    playlist: &Playlist,
    current_source: Option<&PlaylistItem>,
) -> Option<String> {
    if !media_active {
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
    okp_core::youtube_access::youtube_video_id(url)?;
    if current_source == Some(upcoming) {
        return None;
    }
    Some(okp_core::url_start::url_identity(url))
}

/// What the queue should prefetch now: the upcoming watch URL unless the
/// session is private or the replay cache already holds a saved copy of it.
#[must_use]
pub fn queue_prefetch_target(
    media_active: bool,
    private_session: bool,
    playlist: &Playlist,
    current_source: Option<&PlaylistItem>,
    resolver: &SessionUrlResolver,
    replay_cache: &mut SessionReplayCache,
) -> Option<String> {
    if private_session {
        return None;
    }
    let url = upcoming_youtube_watch_url(media_active, playlist, current_source)?;
    let format = resolver.replay_format_for(&url)?;
    (!replay_cache.can_replay(&url, Some(format.as_str()))).then_some(url)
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
        let first = url("https://www.youtube.com/watch?v=aaaaaaaaaa1");
        let second = url("https://www.youtube.com/watch?v=aaaaaaaaaa2");
        let mut playlist =
            Playlist::from_items(vec![first.clone(), second.clone()], Some(&first), false);
        playlist.set_auto_advance(true);
        assert_eq!(
            upcoming_youtube_watch_url(true, &playlist, Some(&first)).as_deref(),
            Some("https://www.youtube.com/watch?v=aaaaaaaaaa2")
        );
    }

    #[test]
    fn prefetch_target_uses_peek_next_when_auto_advance_is_off() {
        let first = url("https://www.youtube.com/watch?v=aaaaaaaaaa1");
        let second = url("https://www.youtube.com/watch?v=aaaaaaaaaa2");
        let mut playlist =
            Playlist::from_items(vec![first.clone(), second.clone()], Some(&first), false);
        playlist.set_auto_advance(false);
        assert_eq!(
            upcoming_youtube_watch_url(true, &playlist, Some(&first)).as_deref(),
            Some("https://www.youtube.com/watch?v=aaaaaaaaaa2")
        );
    }

    #[test]
    fn repeat_one_does_not_prefetch_the_current_watch_url() {
        let only = url("https://www.youtube.com/watch?v=aaaaaaaaaa1");
        let mut playlist = Playlist::from_items(vec![only.clone()], Some(&only), false);
        playlist.set_repeat(RepeatMode::One);
        playlist.set_auto_advance(true);
        assert!(upcoming_youtube_watch_url(true, &playlist, Some(&only)).is_none());
    }

    #[test]
    fn inactive_media_does_not_prefetch() {
        let first = url("https://www.youtube.com/watch?v=aaaaaaaaaa1");
        let second = url("https://www.youtube.com/watch?v=aaaaaaaaaa2");
        let playlist = Playlist::from_items(vec![first.clone(), second], Some(&first), false);
        assert!(upcoming_youtube_watch_url(false, &playlist, Some(&first)).is_none());
    }

    #[test]
    fn local_and_non_youtube_items_do_not_prefetch() {
        let first = url("https://www.youtube.com/watch?v=aaaaaaaaaa1");
        let local = PlaylistItem::Local("/media/song.flac".into());
        let other = url("https://example.com/stream.mp3");
        let playlist = Playlist::from_items(vec![first.clone(), local, other], Some(&first), false);
        assert!(upcoming_youtube_watch_url(true, &playlist, Some(&first)).is_none());
    }

    #[test]
    fn private_session_never_prefetches_the_queue() {
        let first = url("https://www.youtube.com/watch?v=aaaaaaaaaa1");
        let second = url("https://www.youtube.com/watch?v=aaaaaaaaaa2");
        let playlist = Playlist::from_items(vec![first.clone(), second], Some(&first), false);
        let resolver = SessionUrlResolver::new(std::sync::Arc::new(|| {}), Vec::new());
        let mut cache = SessionReplayCache::new(None, false, 0, None, std::sync::Arc::new(|| {}));
        assert!(
            queue_prefetch_target(true, true, &playlist, Some(&first), &resolver, &mut cache)
                .is_none()
        );
    }
}
