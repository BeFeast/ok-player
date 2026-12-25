//! The chapters and storyboards of the pages read in this run, in memory only (#1600).
//!
//! A video opened again while its copy downloads plays from disk, and nothing asks its
//! page again. What the first open read there is kept here for that. An entry is filed
//! under the page's identity, so one video never shows the chapters of another.

use std::collections::VecDeque;
use std::sync::Arc;

use okp_core::resolved_stream_cache::page_key;
use okp_core::url_resolver::{ResolvedChapter, ResolvedUrlStream};
use okp_core::youtube_storyboard::Storyboard;
use okp_core::youtube_storyboard_timeline::StoryboardTimeline;

/// The most pages kept; the one read or used longest ago goes first.
const MAX_PAGES: usize = 32;

#[derive(Clone, Default)]
pub(crate) struct PageDetails {
    pub(crate) chapters: Vec<ResolvedChapter>,
    /// The plan of the chapter frames.
    pub(crate) storyboard: Option<Storyboard>,
    /// The plan of the frames above the seek bar.
    pub(crate) timeline: Option<Arc<StoryboardTimeline>>,
}

#[derive(Default)]
pub(crate) struct PageDetailsStore {
    /// The newest page last.
    pages: VecDeque<(String, PageDetails)>,
}

impl PageDetailsStore {
    /// Keep what `page`, just read, says about the video at `url`. A reply that leaves
    /// a part out does not take away what an earlier one brought. A live stream has no
    /// copy to play again, so nothing of it is kept.
    pub(crate) fn record(&mut self, url: &str, page: &ResolvedUrlStream) {
        let known = self.take(url);
        if page.is_live {
            return;
        }
        let mut details = known.unwrap_or_default();
        if !page.chapters.is_empty() {
            details.chapters.clone_from(&page.chapters);
        }
        if page.storyboard.is_some() {
            details.storyboard.clone_from(&page.storyboard);
        }
        if page.storyboard_timeline.is_some() {
            details.timeline.clone_from(&page.storyboard_timeline);
        }
        if details.chapters.is_empty() && details.storyboard.is_none() && details.timeline.is_none()
        {
            return;
        }
        self.keep(url, details);
    }

    /// What is known about the video at `url`.
    pub(crate) fn get(&mut self, url: &str) -> Option<PageDetails> {
        let details = self.take(url)?;
        self.keep(url, details.clone());
        Some(details)
    }

    fn take(&mut self, url: &str) -> Option<PageDetails> {
        let key = page_key(url);
        let index = self.pages.iter().position(|(page, _)| *page == key)?;
        self.pages.remove(index).map(|(_, details)| details)
    }

    fn keep(&mut self, url: &str, details: PageDetails) {
        self.pages.push_back((page_key(url), details));
        if self.pages.len() > MAX_PAGES {
            self.pages.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_core::url_resolver::parse_yt_dlp_json;

    fn page(url: &str, chapters: &str, live: bool) -> ResolvedUrlStream {
        parse_yt_dlp_json(
            &format!(
                r#"{{"url":"https://example.org/talk.mp4","duration":10,"is_live":{live},
                    "chapters":[{chapters}]}}"#
            ),
            url,
        )
        .unwrap()
    }

    fn titles(store: &mut PageDetailsStore, url: &str) -> Option<Vec<String>> {
        store.get(url).map(|details| {
            details
                .chapters
                .into_iter()
                .filter_map(|chapter| chapter.title)
                .collect()
        })
    }

    const TWO: &str = r#"{"start_time":0,"title":"One"},{"start_time":5,"title":"Two"}"#;

    #[test]
    fn every_address_of_one_video_finds_its_page_and_another_video_does_not() {
        let mut store = PageDetailsStore::default();
        let watch = "https://www.youtube.com/watch?v=0123456789a";
        store.record(watch, &page(watch, TWO, false));
        let expected = Some(vec!["One".to_owned(), "Two".to_owned()]);
        assert_eq!(titles(&mut store, "https://youtu.be/0123456789a"), expected);
        assert_eq!(titles(&mut store, "https://youtu.be/9876543210z"), None);
    }

    #[test]
    fn a_reply_without_chapters_keeps_the_ones_read_before_and_a_live_stream_drops_them() {
        let mut store = PageDetailsStore::default();
        let url = "https://example.org/talk";
        store.record(url, &page(url, TWO, false));
        store.record(url, &page(url, "", false));
        assert_eq!(titles(&mut store, url).map(|titles| titles.len()), Some(2));
        store.record(url, &page(url, TWO, true));
        assert_eq!(titles(&mut store, url), None);
    }

    #[test]
    fn the_page_used_longest_ago_goes_first() {
        let mut store = PageDetailsStore::default();
        let url = |index: usize| format!("https://example.org/talk-{index}");
        for index in 0..MAX_PAGES {
            store.record(&url(index), &page(&url(index), TWO, false));
        }
        assert!(store.get(&url(0)).is_some());
        store.record(&url(MAX_PAGES), &page(&url(MAX_PAGES), TWO, false));
        assert!(store.get(&url(0)).is_some(), "it was used just now");
        assert!(store.get(&url(1)).is_none());
        assert_eq!(store.pages.len(), MAX_PAGES);
    }
}
