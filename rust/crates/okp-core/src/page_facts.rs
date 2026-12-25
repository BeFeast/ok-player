//! What the player has read about the pages of online videos: title, channel, date,
//! description, picture and chapters. Save Video writes them into the saved file.
//!
//! Every resolver of the core reports what it learned with [`remember`], so a page that was
//! opened is not asked for again. The facts stay in the memory of this process: nothing here
//! touches disk, and no stream address or cookie is kept.

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex, PoisonError};

use serde::Deserialize;

use crate::resolved_stream_cache::page_key;
use crate::url_poster;
use crate::url_resolver::{ResolvedChapter, ResolvedUrlStream};
use crate::youtube_access::{self, YoutubeVideo, YoutubeVideoDetails};
use crate::youtube_open;

/// The most pages remembered; the one used longest ago goes first.
const MAX_PAGES: usize = 64;
const MAX_CHAPTERS: usize = 1000;
const MAX_LABEL_CHARS: usize = 300;
const MAX_DESCRIPTION_CHARS: usize = 5000;
/// Large enough for the wall of a media centre, small beside any video.
const COVER_MAX_SIZE: (u32, u32) = (1280, 720);

/// One chapter of a page.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct PageChapter {
    /// Seconds from the beginning of the video.
    pub start: f64,
    #[serde(default)]
    pub title: Option<String>,
}

/// The public facts of one page. Every one of them may be missing.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct PageFacts {
    pub title: Option<String>,
    pub channel: Option<String>,
    /// `YYYY-MM-DD`.
    pub published: Option<String>,
    pub description: Option<String>,
    pub thumbnail_url: Option<String>,
    pub chapters: Vec<PageChapter>,
    /// The chapters were read, so an empty list means that the video has none.
    pub chapters_known: bool,
}

impl PageFacts {
    /// `None` when `stream` is live, when YouTube answered with another video, and for a clip of
    /// YouTube: it comes with the chapters of the whole video it was cut from.
    fn from_stream(stream: &ResolvedUrlStream, chapters_known: bool) -> Option<Self> {
        let is_youtube = youtube_open::is_youtube_url(&stream.original_url);
        if stream.is_live || (is_youtube && stream.youtube.is_none()) {
            return None;
        }
        let (description, details) = match (&stream.youtube, &stream.web_page) {
            (Some(page), _) => (page.description.clone(), page.details.clone()),
            (None, Some(page)) => (page.description.clone(), page.details.clone()),
            (None, None) => (None, YoutubeVideoDetails::default()),
        };
        Some(Self {
            title: stream.title.clone(),
            channel: details.channel,
            published: details.published,
            description,
            thumbnail_url: stream.thumbnail_url.clone(),
            chapters: page_chapters(&stream.chapters),
            chapters_known,
        })
    }

    pub(crate) fn from_watch_page(
        title: Option<String>,
        chapters: &[ResolvedChapter],
        page: Option<&YoutubeVideo>,
    ) -> Self {
        let details = page.map(|page| page.details.clone()).unwrap_or_default();
        Self {
            title,
            channel: details.channel,
            published: details.published,
            description: page.and_then(|page| page.description.clone()),
            thumbnail_url: None,
            chapters: page_chapters(chapters),
            // This reply may keep quiet about them, so none here does not mean none.
            chapters_known: false,
        }
    }

    /// Bound every text, drop what names a private address, and put the chapters in order.
    fn sanitized(self) -> Self {
        let title = self
            .title
            .filter(|title| youtube_access::is_video_title(title));
        let mut chapters: Vec<PageChapter> = self
            .chapters
            .into_iter()
            .filter(|chapter| chapter.start.is_finite() && chapter.start >= 0.0)
            .map(|chapter| PageChapter {
                start: chapter.start,
                title: chapter
                    .title
                    .and_then(|title| youtube_access::label(&title, MAX_LABEL_CHARS)),
            })
            .collect();
        chapters.sort_by(|a, b| a.start.total_cmp(&b.start));
        chapters.dedup_by(|later, earlier| later.start == earlier.start);
        chapters.truncate(MAX_CHAPTERS);
        Self {
            title: title.and_then(|title| youtube_access::label(&title, MAX_LABEL_CHARS)),
            channel: self
                .channel
                .and_then(|channel| youtube_access::label(&channel, MAX_LABEL_CHARS)),
            published: self
                .published
                .and_then(|date| youtube_access::published_date(&date)),
            description: self
                .description
                .and_then(|text| youtube_access::public_text(&text, MAX_DESCRIPTION_CHARS)),
            thumbnail_url: self
                .thumbnail_url
                .filter(|url| url_poster::fetchable_thumbnail_url(url).is_some()),
            chapters_known: self.chapters_known || !chapters.is_empty(),
            chapters,
        }
    }

    /// Take every fact `newer` knows, keeping what it does not.
    fn merge(&mut self, newer: Self) {
        fn take<T>(known: &mut Option<T>, newer: Option<T>) {
            if newer.is_some() {
                *known = newer;
            }
        }
        take(&mut self.title, newer.title);
        take(&mut self.channel, newer.channel);
        take(&mut self.published, newer.published);
        take(&mut self.description, newer.description);
        take(&mut self.thumbnail_url, newer.thumbnail_url);
        if !newer.chapters.is_empty() {
            self.chapters = newer.chapters;
        }
        self.chapters_known |= newer.chapters_known;
    }
}

fn page_chapters(chapters: &[ResolvedChapter]) -> Vec<PageChapter> {
    chapters
        .iter()
        .map(|chapter| PageChapter {
            start: chapter.start,
            title: chapter.title.clone(),
        })
        .collect()
}

/// The page used last is at the back.
static PAGES: LazyLock<Mutex<VecDeque<(String, PageFacts)>>> = LazyLock::new(Mutex::default);

/// Add `facts` to what is known about the page `url`.
pub fn remember(url: &str, facts: PageFacts) {
    let key = page_key(url);
    let facts = facts.sanitized();
    let mut pages = PAGES.lock().unwrap_or_else(PoisonError::into_inner);
    let mut known = pages
        .iter()
        .position(|(page, _)| *page == key)
        .and_then(|index| pages.remove(index))
        .map(|(_, known)| known)
        .unwrap_or_default();
    known.merge(facts);
    pages.push_back((key, known));
    while pages.len() > MAX_PAGES {
        pages.pop_front();
    }
}

/// Remember the page `stream` was resolved from. `chapters_known` says that this resolver
/// reports the chapters of a video that has some.
pub(crate) fn remember_stream(stream: &ResolvedUrlStream, chapters_known: bool) {
    if let Some(facts) = PageFacts::from_stream(stream, chapters_known) {
        remember(&stream.original_url, facts);
    }
}

/// What is known about the page `url`.
#[must_use]
pub fn recall(url: &str) -> Option<PageFacts> {
    let key = page_key(url);
    let mut pages = PAGES.lock().unwrap_or_else(PoisonError::into_inner);
    let index = pages.iter().position(|(page, _)| *page == key)?;
    let entry = pages.remove(index)?;
    let facts = entry.1.clone();
    pages.push_back(entry);
    Some(facts)
}

/// Read a YouTube page that was not opened: one request without cookies, which blocks for up to
/// ten seconds. `None` for any other site, and when YouTube did not answer.
#[must_use]
pub fn look_up(url: &str) -> Option<PageFacts> {
    crate::youtube_direct_signed::fetch_page_facts(url)?;
    recall(url)
}

/// The picture of the page `url` as a JPEG. Blocks for the network, for up to twenty seconds.
#[must_use]
pub fn fetch_cover(url: &str, facts: &PageFacts) -> Option<Vec<u8>> {
    url_poster::fetch_page_picture(url, facts.thumbnail_url.as_deref(), COVER_MAX_SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chapter(start: f64, title: &str) -> PageChapter {
        PageChapter {
            start,
            title: Some(title.to_owned()),
        }
    }

    #[test]
    fn a_later_reader_adds_to_the_page_and_erases_nothing() {
        remember(
            "https://youtu.be/factsMerge1?si=share",
            PageFacts {
                title: Some("A film".to_owned()),
                description: Some("What it is about".to_owned()),
                ..PageFacts::default()
            },
        );
        let url = "https://www.youtube.com/watch?v=factsMerge1";
        assert!(!recall(url).unwrap().chapters_known);

        remember(
            url,
            PageFacts {
                channel: Some("A channel".to_owned()),
                chapters: vec![chapter(60.0, "Two"), chapter(0.0, "One")],
                ..PageFacts::default()
            },
        );
        remember(
            url,
            PageFacts {
                chapters_known: true,
                ..PageFacts::default()
            },
        );

        let facts = recall(url).unwrap();
        assert_eq!(facts.title.as_deref(), Some("A film"));
        assert_eq!(facts.channel.as_deref(), Some("A channel"));
        assert_eq!(facts.description.as_deref(), Some("What it is about"));
        assert_eq!(facts.chapters, [chapter(0.0, "One"), chapter(60.0, "Two")]);
        assert!(facts.chapters_known);
        assert_eq!(recall("https://youtu.be/factsMerge2"), None);
    }

    #[test]
    fn what_names_a_private_address_is_not_kept() {
        let url = "https://www.youtube.com/watch?v=factsPriv01";
        remember(
            url,
            PageFacts {
                title: Some("https://r1.googlevideo.com/videoplayback?expire=1".to_owned()),
                channel: Some("A\nchannel\u{0}".to_owned()),
                published: Some("20240230".to_owned()),
                description: Some("see https://r1.googlevideo.com/videoplayback".to_owned()),
                thumbnail_url: Some("file:///etc/passwd".to_owned()),
                chapters: vec![
                    chapter(f64::NAN, "never"),
                    chapter(-1.0, "before"),
                    chapter(5.0, "line\nbreak"),
                ],
                chapters_known: false,
            },
        );

        assert_eq!(
            recall(url).unwrap(),
            PageFacts {
                channel: Some("A channel".to_owned()),
                chapters: vec![chapter(5.0, "line break")],
                chapters_known: true,
                ..PageFacts::default()
            }
        );
    }

    #[test]
    fn an_opened_page_is_remembered_and_a_substitute_is_not() {
        let page = |id: &str| {
            serde_json::json!({
                "id": id, "title": "A film", "channel": "A channel", "upload_date": "20240302",
                "description": "About", "duration": 90, "thumbnail": "https://i.ytimg.com/vi/x/a.jpg",
                "url": "https://r1.googlevideo.com/videoplayback", "vcodec": "avc1", "acodec": "mp4a",
                "chapters": [{"start_time": 0, "title": "One"}, {"start_time": 30, "title": "Two"}],
            })
            .to_string()
        };
        let url = "https://www.youtube.com/watch?v=factsOpen01";
        crate::url_resolver::parse_yt_dlp_json(&page("factsOpen01"), url).unwrap();

        let facts = recall("https://youtu.be/factsOpen01").unwrap();
        assert_eq!(facts.title.as_deref(), Some("A film"));
        assert_eq!(facts.channel.as_deref(), Some("A channel"));
        assert_eq!(facts.published.as_deref(), Some("2024-03-02"));
        assert_eq!(facts.description.as_deref(), Some("About"));
        assert_eq!(facts.chapters, [chapter(0.0, "One"), chapter(30.0, "Two")]);

        let paid = "https://www.youtube.com/watch?v=factsPaid01";
        crate::url_resolver::parse_yt_dlp_json(&page("trailer0001"), paid).unwrap();
        assert_eq!(recall(paid), None);

        let clip = "https://www.youtube.com/clip/UgkxFactsClip01";
        crate::url_resolver::parse_yt_dlp_json(&page("factsClip01"), clip).unwrap();
        assert_eq!(recall(clip), None, "the chapters are of the whole video");
    }

    #[test]
    fn a_page_without_chapters_is_known_to_have_none() {
        let url = "https://www.youtube.com/watch?v=factsNone01";
        let page = r#"{"id":"factsNone01","title":"A clip","duration":9,
            "url":"https://r1.googlevideo.com/videoplayback"}"#;
        crate::url_resolver::parse_yt_dlp_json(page, url).unwrap();

        let facts = recall(url).unwrap();
        assert!(facts.chapters_known && facts.chapters.is_empty());
    }
}
