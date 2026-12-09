//! Portable chapters and bookmarks projection and actions for a [`crate::Session`].
//!
//! Chapter selection, current-chapter tracking, Prev/Next chapter stepping, the
//! explicit Detect chapters action, and per-file bookmark persistence (respecting
//! Private Session and atomic rollback on unwritable storage) all live in shared
//! Rust so shells only present the projected [`ChaptersView`] and dispatch
//! [`ChaptersAction`].
//!
//! The copy and sections follow the Linux side panel, the reference shell
//! (decision 2026-12-07). A shell that drives its own engine (Linux GTK) projects
//! the same view through [`ChaptersInput`] and keeps per-media detection state in a
//! [`ChapterDetector`]; the session engine does both itself for its clients.

use okp_core::bookmarks::DEFAULT_BOOKMARK_TITLE;
use okp_core::chapter_math::ChapterDetection;
use okp_core::{chapter_math, time_code};
use serde::{Deserialize, Serialize};

use crate::protocol::{Chapter, SessionSnapshot, SourceKind, Status};

/// Honest empty-state copy for media without embedded chapters or interval markers.
pub const EMPTY_CHAPTERS_MESSAGE: &str = "No chapters in this media yet.";
/// Heading over the Detect chapters row.
pub const SCENE_DETECTION_HEADING: &str = "SCENE DETECTION";
/// Title of the idle Detect chapters row.
pub const DETECT_CHAPTERS_TITLE: &str = "Detect chapters";
/// Subtitle of the idle Detect chapters row.
pub const DETECT_CHAPTERS_SUBTITLE: &str = "Scan for scene changes in the background";
/// Status and notice when Detect chapters runs without a scene-detection engine.
pub const SCENE_DETECTION_UNAVAILABLE_MESSAGE: &str = "Scene detection isn't available yet";
/// No shell has a scene-detection engine wired yet. Keeping the capability explicit lets
/// Detect chapters resolve to an honest unavailable state instead of fake progress.
pub const SCENE_DETECTION_ENGINE_AVAILABLE: bool = false;
/// Caption under the interval markers heading (the Linux side panel's copy).
pub const INTERVAL_MARKERS_CAPTION: &str =
    "Evenly spaced preview points for media without chapter metadata.";
/// Notice displayed while Private Session prevents saving new bookmarks.
pub const PRIVATE_BOOKMARKS_NOTICE: &str = "Private session is on — new bookmarks won’t be saved.";

/// `{"chapters":{"action":{...}}}` inside a command envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ChaptersAction {
    /// Seek to the embedded chapter at `index` (0-based).
    Select { index: usize },
    /// Step to the previous embedded chapter from the current playhead.
    Previous {},
    /// Step to the next embedded chapter from the current playhead.
    Next {},
    /// Save a persistent bookmark at `time` (or the current playhead when `null`),
    /// optionally with a custom `title`.
    AddBookmark {
        #[serde(default)]
        time: Option<f64>,
        #[serde(default)]
        title: Option<String>,
    },
    /// Rename the persistent bookmark matching `time`.
    RenameBookmark { time: f64, title: String },
    /// Remove the persistent bookmark matching `time`.
    RemoveBookmark { time: f64 },
    /// Seek to the bookmark at `time`.
    JumpBookmark { time: f64 },
    /// Start scene detection for media without embedded chapters.
    DetectChapters {},
}

/// The answer to a bookmark mutation inside `{"result":{"chapters":{"result":{...}}}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ChaptersActionResult {
    /// Persisted to disk.
    Done { message: String },
    /// Valid, but nothing changed (duplicate position or no matching bookmark).
    Unchanged { message: String },
    /// Blocked by Private Session; nothing was recorded or written.
    Suppressed { message: String },
    /// Refused or could not be saved; in-memory state was rolled back.
    Failed { message: String },
}

/// One embedded chapter row projected for the Chapters panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChapterRow {
    pub index: usize,
    /// Start timestamp in seconds.
    pub time: f64,
    /// Embedded chapter title, or `"Chapter N"` fallback.
    pub title: String,
    /// Formatted timestamp (`MM:SS` or `HH:MM:SS`).
    pub time_label: String,
    /// Whether the playhead currently sits inside this chapter.
    pub is_current: bool,
    /// A cached preview frame for this chapter, when the shell has one
    /// ([`ChaptersView::attach_thumbnails`]); `null` while none exists.
    #[serde(default)]
    pub thumbnail: Option<String>,
}

/// The Detect chapters section shown while media has no embedded chapters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DetectionRow {
    /// [`SCENE_DETECTION_HEADING`].
    pub heading: String,
    /// The action title while idle, otherwise the detection status.
    pub title: String,
    /// The idle action's subtitle; `null` for a status.
    pub subtitle: Option<String>,
    /// True while activating the row starts detection
    /// ([`ChaptersAction::DetectChapters`]).
    pub can_detect: bool,
}

impl DetectionRow {
    fn project(detection: ChapterDetection) -> Self {
        let status = |title: String| Self {
            heading: SCENE_DETECTION_HEADING.to_owned(),
            title,
            subtitle: None,
            can_detect: false,
        };
        match detection {
            ChapterDetection::Idle => Self {
                heading: SCENE_DETECTION_HEADING.to_owned(),
                title: DETECT_CHAPTERS_TITLE.to_owned(),
                subtitle: Some(DETECT_CHAPTERS_SUBTITLE.to_owned()),
                can_detect: true,
            },
            ChapterDetection::Detecting { percent } => {
                status(format!("Detecting chapters… {percent}%"))
            }
            ChapterDetection::Done { count } => status(format!("Detected {count} chapters")),
            ChapterDetection::Unavailable => status(SCENE_DETECTION_UNAVAILABLE_MESSAGE.to_owned()),
        }
    }
}

/// One persistent bookmark row projected for the Chapters panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BookmarkRow {
    /// Saved timestamp in seconds.
    pub time: f64,
    /// User-assigned name, or `null` when unnamed.
    pub custom_title: Option<String>,
    /// Display title (`custom_title`, or `"Bookmark"` when unnamed).
    pub title: String,
    /// Formatted timestamp (`MM:SS` or `HH:MM:SS`).
    pub time_label: String,
}

/// One evenly spaced preview point of media without chapter metadata
/// (`okp_core::chapter_math::fallback_interval_chapters`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntervalMarkerRow {
    /// 0-based marker index.
    pub index: usize,
    /// Marker time in seconds; a click seeks here.
    pub time: f64,
    /// `"Marker N"`.
    pub title: String,
    /// Formatted timestamp (`MM:SS` or `HH:MM:SS`).
    pub time_label: String,
}

/// What the Chapters tab and OSC chapter arrows render for the current session state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChaptersView {
    pub chapters: Vec<ChapterRow>,
    pub current_index: Option<usize>,
    /// Whether OSC Previous chapter can step back from the current playhead.
    pub can_previous: bool,
    /// Whether OSC Next chapter can step forward from the current playhead.
    pub can_next: bool,
    /// `"CHAPTERS · N"` when chapters exist, `null` when empty.
    pub chapters_heading: Option<String>,
    /// The Detect chapters section: present while media without embedded chapters is
    /// loaded, above the interval markers or the empty state (as on Linux).
    pub detection: Option<DetectionRow>,
    /// Honest empty-state message when there are neither chapters nor interval markers.
    pub empty_message: Option<String>,
    /// Evenly spaced preview points while the media has no embedded chapters and is
    /// long enough for them, as the Linux side panel shows; never mixed with
    /// embedded chapters, and not chapters for the OSC arrows.
    pub markers: Vec<IntervalMarkerRow>,
    /// `"INTERVAL MARKERS · N"` when markers exist, `null` otherwise.
    pub markers_heading: Option<String>,
    /// [`INTERVAL_MARKERS_CAPTION`] when markers exist, `null` otherwise.
    pub markers_caption: Option<String>,
    /// Interval marker positions as 0..1 fractions of duration for timeline ticks, as the
    /// Linux timeline draws them: only inside the media (the marker at 0 has no tick).
    pub marker_ticks: Vec<f64>,
    pub bookmarks: Vec<BookmarkRow>,
    /// `"BOOKMARKS · N"` when the active source supports persistent bookmarks.
    pub bookmarks_heading: Option<String>,
    /// Bookmark positions as 0..1 fractions of duration for timeline markers.
    pub bookmark_ticks: Vec<f64>,
    /// True when a local file is loaded (streams do not carry persistent bookmarks).
    pub bookmarks_supported: bool,
    /// True when adding a bookmark is currently actionable (local file, active playhead, not private).
    pub can_add_bookmark: bool,
    pub private_session: bool,
    /// Explicit notice when Private Session prevents saving new bookmarks.
    pub privacy_notice: Option<String>,
}

/// What a shell knows about the current media, enough to project a [`ChaptersView`].
///
/// The session engine builds it from its [`SessionSnapshot`]; a shell that drives its
/// own engine (Linux GTK) builds it from what that engine reports.
#[derive(Debug, Clone, Copy)]
pub struct ChaptersInput<'a> {
    /// The kind of the loaded media, `None` while nothing is loaded.
    pub source: Option<SourceKind>,
    /// Whether playback is playing or paused (not loading, idle or ended).
    pub active: bool,
    /// The playhead in seconds, when known.
    pub time_pos: Option<f64>,
    /// The media duration in seconds, when known.
    pub duration: Option<f64>,
    /// Embedded chapters as the engine reports them.
    pub chapters: &'a [Chapter],
    /// The local file's persisted `(time, custom_title)` bookmarks.
    pub bookmarks: &'a [(f64, Option<String>)],
    pub private_session: bool,
    /// The media's Detect chapters state ([`ChapterDetector::state`]).
    pub detection: ChapterDetection,
}

impl ChaptersView {
    /// Project chapters, OSC prev/next eligibility, detection, and bookmarks from
    /// `snapshot` and the current local file's persisted bookmarks.
    #[must_use]
    pub fn project(
        snapshot: &SessionSnapshot,
        bookmarks: &[(f64, Option<String>)],
        private_session: bool,
        detection: ChapterDetection,
    ) -> Self {
        Self::from_input(&ChaptersInput {
            source: snapshot.source.as_ref().map(|source| source.kind),
            active: matches!(snapshot.status, Status::Playing | Status::Paused),
            time_pos: snapshot.time_pos,
            duration: snapshot.duration,
            chapters: &snapshot.chapters,
            bookmarks,
            private_session,
            detection,
        })
    }

    /// Project the view from what a shell knows about the current media.
    #[must_use]
    pub fn from_input(input: &ChaptersInput<'_>) -> Self {
        let has_media = input.source.is_some();
        let bookmarks_supported = input.source == Some(SourceKind::Local);
        let private_session = input.private_session;
        let duration = input
            .duration
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or(0.0);

        let chapter_times: Vec<f64> = input.chapters.iter().map(|chapter| chapter.time).collect();
        let current_index = input
            .time_pos
            .filter(|pos| pos.is_finite())
            .and_then(|pos| {
                chapter_math::current_index(&chapter_times, pos, chapter_math::DEFAULT_EPSILON)
            });

        let active = input.active;
        let can_previous =
            active && chapter_math::jump_target(current_index, -1, input.chapters.len()).is_some();
        let can_next =
            active && chapter_math::jump_target(current_index, 1, input.chapters.len()).is_some();

        let chapters: Vec<ChapterRow> = input
            .chapters
            .iter()
            .enumerate()
            .map(|(index, chapter)| {
                let title = chapter
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Chapter {}", index + 1));
                let time = if chapter.time.is_finite() {
                    chapter.time.max(0.0)
                } else {
                    0.0
                };
                ChapterRow {
                    index,
                    time,
                    title,
                    time_label: time_code::format_clock(time),
                    is_current: current_index == Some(index),
                    thumbnail: None,
                }
            })
            .collect();

        let chapters_heading =
            (!chapters.is_empty()).then(|| format!("CHAPTERS · {}", chapters.len()));
        let detection =
            (has_media && chapters.is_empty()).then(|| DetectionRow::project(input.detection));
        let markers: Vec<IntervalMarkerRow> = if has_media
            && chapter_math::active_chapter_source(!chapters.is_empty(), duration)
                == Some(chapter_math::ChapterSource::Interval)
        {
            chapter_math::fallback_interval_chapters(duration)
                .into_iter()
                .map(|marker| IntervalMarkerRow {
                    index: marker.index,
                    time: marker.time,
                    title: format!(
                        "{} {}",
                        chapter_math::ChapterSource::Interval.label(),
                        marker.index + 1
                    ),
                    time_label: time_code::format_clock(marker.time),
                })
                .collect()
        } else {
            Vec::new()
        };
        let markers_heading =
            (!markers.is_empty()).then(|| format!("INTERVAL MARKERS · {}", markers.len()));
        let markers_caption = (!markers.is_empty()).then(|| INTERVAL_MARKERS_CAPTION.to_owned());
        let marker_times: Vec<f64> = markers
            .iter()
            .map(|marker| marker.time)
            .filter(|time| *time > 0.0 && *time < duration)
            .collect();
        let marker_ticks = chapter_math::fractions(&marker_times, duration);
        let empty_message = (has_media && chapters.is_empty() && markers.is_empty())
            .then(|| EMPTY_CHAPTERS_MESSAGE.to_owned());

        let bookmark_rows: Vec<BookmarkRow> = if bookmarks_supported {
            input
                .bookmarks
                .iter()
                .filter(|(time, _)| time.is_finite() && *time >= 0.0)
                .map(|(time, custom_title)| BookmarkRow {
                    time: *time,
                    custom_title: custom_title.clone(),
                    title: custom_title
                        .clone()
                        .unwrap_or_else(|| DEFAULT_BOOKMARK_TITLE.to_owned()),
                    time_label: time_code::format_clock(*time),
                })
                .collect()
        } else {
            Vec::new()
        };

        let bookmark_times: Vec<f64> = bookmark_rows
            .iter()
            .map(|row| row.time)
            .filter(|time| *time > 0.0 && (duration <= 0.0 || *time < duration))
            .collect();
        let bookmark_ticks = chapter_math::fractions(&bookmark_times, duration);

        let bookmarks_heading =
            bookmarks_supported.then(|| format!("BOOKMARKS · {}", bookmark_rows.len()));
        let has_position = input
            .time_pos
            .is_some_and(|pos| pos.is_finite() && pos >= 0.0);
        let can_add_bookmark = bookmarks_supported && active && has_position && !private_session;
        let privacy_notice =
            (bookmarks_supported && private_session).then(|| PRIVATE_BOOKMARKS_NOTICE.to_owned());

        Self {
            chapters,
            current_index,
            can_previous,
            can_next,
            chapters_heading,
            detection,
            empty_message,
            markers,
            markers_heading,
            markers_caption,
            marker_ticks,
            bookmarks: bookmark_rows,
            bookmarks_heading,
            bookmark_ticks,
            bookmarks_supported,
            can_add_bookmark,
            private_session,
            privacy_notice,
        }
    }

    /// Fill each chapter row's [`ChapterRow::thumbnail`] from the shell's frame cache.
    /// Platform I/O stays in the shell; the view only carries the result.
    pub fn attach_thumbnails(&mut self, mut lookup: impl FnMut(&ChapterRow) -> Option<String>) {
        for row in &mut self.chapters {
            row.thumbnail = lookup(row);
        }
    }
}

/// What starting Detect chapters did ([`ChapterDetector::begin`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectOutcome {
    /// Nothing is loaded.
    NoMedia,
    /// A detection run is already in progress; nothing changed.
    AlreadyRunning,
    /// Detection started and reports progress.
    Started,
    /// No engine exists; the state is now unavailable and the shell shows `message`.
    Unavailable { message: &'static str },
}

/// Detect chapters state of one media item. The state belongs to the item: a different
/// source resets it, so an unavailable or finished result never leaks into the next file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChapterDetector {
    source: Option<String>,
    state: ChapterDetection,
}

impl ChapterDetector {
    /// Follow the loaded media (`None` while nothing is loaded); a change resets the state.
    pub fn observe_source(&mut self, source: Option<&str>) {
        if self.source.as_deref() != source {
            self.source = source.map(str::to_owned);
            self.state = ChapterDetection::default();
        }
    }

    /// The current item's detection state.
    #[must_use]
    pub fn state(&self) -> ChapterDetection {
        self.state
    }

    /// The detection state of `source` without following it: idle for any item other
    /// than the one the state belongs to.
    #[must_use]
    pub fn state_for(&self, source: Option<&str>) -> ChapterDetection {
        if self.source.as_deref() == source {
            self.state
        } else {
            ChapterDetection::default()
        }
    }

    /// Start detection for the current item.
    pub fn begin(&mut self) -> DetectOutcome {
        self.begin_with(SCENE_DETECTION_ENGINE_AVAILABLE)
    }

    fn begin_with(&mut self, engine_available: bool) -> DetectOutcome {
        if self.source.is_none() {
            return DetectOutcome::NoMedia;
        }
        if self.state.is_running() {
            return DetectOutcome::AlreadyRunning;
        }
        self.state = ChapterDetection::begin(engine_available);
        if self.state == ChapterDetection::Unavailable {
            DetectOutcome::Unavailable {
                message: SCENE_DETECTION_UNAVAILABLE_MESSAGE,
            }
        } else {
            DetectOutcome::Started
        }
    }
}

/// Target chapter start time for a previous (`-1`) or next (`+1`) chapter step,
/// or `None` when at a boundary or when there are no chapters.
#[must_use]
pub(crate) fn jump_time(snapshot: &SessionSnapshot, delta: i32) -> Option<f64> {
    let position = snapshot.time_pos.filter(|pos| pos.is_finite())?;
    let times: Vec<f64> = snapshot
        .chapters
        .iter()
        .map(|chapter| chapter.time)
        .collect();
    let current = chapter_math::current_index(&times, position, chapter_math::DEFAULT_EPSILON);
    chapter_math::jump_target(current, delta, snapshot.chapters.len())
        .and_then(|index| snapshot.chapters.get(index))
        .map(|chapter| chapter.time)
        .filter(|time| time.is_finite() && *time >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Chapter, MediaSource};

    fn local_snapshot(time_pos: Option<f64>, duration: Option<f64>) -> SessionSnapshot {
        SessionSnapshot {
            status: Status::Playing,
            source: Some(MediaSource {
                kind: SourceKind::Local,
                location: "/Users/example/Movies/film.mkv".to_owned(),
                path_bytes: None,
            }),
            time_pos,
            duration,
            ..SessionSnapshot::default()
        }
    }

    #[test]
    fn projects_current_chapter_and_osc_step_boundaries() {
        let mut snapshot = local_snapshot(Some(1.0), Some(180.0));
        snapshot.chapters = vec![
            Chapter {
                index: 0,
                time: 0.0,
                title: Some("Cold Open".to_owned()),
            },
            Chapter {
                index: 1,
                time: 60.0,
                title: None,
            },
            Chapter {
                index: 2,
                time: 120.0,
                title: Some("Finale".to_owned()),
            },
        ];

        let at_first = ChaptersView::project(&snapshot, &[], false, ChapterDetection::Idle);
        assert_eq!(at_first.current_index, Some(0));
        assert!(!at_first.can_previous);
        assert!(at_first.can_next);
        assert_eq!(at_first.chapters_heading.as_deref(), Some("CHAPTERS · 3"));
        assert_eq!(at_first.empty_message, None);
        assert_eq!(at_first.chapters[0].title, "Cold Open");
        assert!(at_first.chapters[0].is_current);
        assert_eq!(at_first.chapters[1].title, "Chapter 2");
        assert_eq!(at_first.chapters[1].time_label, "01:00");
        assert_eq!(jump_time(&snapshot, -1), None);
        assert_eq!(jump_time(&snapshot, 1), Some(60.0));

        snapshot.time_pos = Some(65.0);
        let at_middle = ChaptersView::project(&snapshot, &[], false, ChapterDetection::Idle);
        assert_eq!(at_middle.current_index, Some(1));
        assert!(at_middle.can_previous);
        assert!(at_middle.can_next);
        assert_eq!(jump_time(&snapshot, -1), Some(0.0));
        assert_eq!(jump_time(&snapshot, 1), Some(120.0));

        snapshot.time_pos = Some(130.0);
        let at_last = ChaptersView::project(&snapshot, &[], false, ChapterDetection::Idle);
        assert_eq!(at_last.current_index, Some(2));
        assert!(at_last.can_previous);
        assert!(!at_last.can_next);
        assert_eq!(jump_time(&snapshot, -1), Some(60.0));
        assert_eq!(jump_time(&snapshot, 1), None);
    }

    #[test]
    fn chapterless_file_gets_linux_interval_markers_and_no_chapter_steps() {
        let snapshot = local_snapshot(Some(4.0), Some(600.0));
        let view = ChaptersView::project(&snapshot, &[], false, ChapterDetection::Idle);
        assert!(view.chapters.is_empty());
        assert_eq!(view.current_index, None);
        assert!(
            !view.can_previous,
            "markers are not chapters for the OSC arrows"
        );
        assert!(!view.can_next);
        assert_eq!(view.chapters_heading, None);
        // The same rule and spacing as the Linux side panel (`chapter_math`).
        let expected = chapter_math::fallback_interval_chapters(600.0);
        assert_eq!(view.markers.len(), expected.len());
        assert_eq!(view.markers.len(), 10, "every minute of a ten-minute file");
        for (row, marker) in view.markers.iter().zip(&expected) {
            assert_eq!((row.index, row.time), (marker.index, marker.time));
        }
        assert_eq!(view.markers[0].title, "Marker 1");
        assert_eq!(view.markers[0].time_label, "00:00");
        assert_eq!(view.markers[9].title, "Marker 10");
        assert_eq!(view.markers[9].time_label, "09:00");
        assert_eq!(
            view.markers_heading.as_deref(),
            Some("INTERVAL MARKERS · 10")
        );
        assert_eq!(
            view.markers_caption.as_deref(),
            Some(INTERVAL_MARKERS_CAPTION)
        );
        assert_eq!(view.empty_message, None, "markers replace the empty state");
        // Timeline ticks at every marker inside the media, as the Linux timeline draws them
        // (the marker at 0 coincides with the start and gets no tick).
        let ticks: Vec<f64> = (1..10)
            .map(|minute| f64::from(minute) * 60.0 / 600.0)
            .collect();
        assert_eq!(view.marker_ticks, ticks);
        assert!(view.bookmarks_supported);
        assert_eq!(view.bookmarks_heading.as_deref(), Some("BOOKMARKS · 0"));
        assert!(view.can_add_bookmark);
    }

    #[test]
    fn embedded_chapters_win_and_short_or_unknown_media_keeps_the_empty_state() {
        let mut chaptered = local_snapshot(Some(4.0), Some(600.0));
        chaptered.chapters = vec![Chapter {
            index: 0,
            time: 0.0,
            title: Some("Intro".to_owned()),
        }];
        let view = ChaptersView::project(&chaptered, &[], false, ChapterDetection::Idle);
        assert_eq!(view.chapters.len(), 1);
        assert!(
            view.markers.is_empty(),
            "never mixed with embedded chapters"
        );
        assert_eq!(view.markers_heading, None);
        assert_eq!(view.markers_caption, None);
        assert!(
            view.marker_ticks.is_empty(),
            "no marker ticks next to chapters"
        );

        for duration in [Some(8.0), Some(30.0), None] {
            let view = ChaptersView::project(
                &local_snapshot(Some(1.0), duration),
                &[],
                false,
                ChapterDetection::Idle,
            );
            assert!(view.markers.is_empty(), "{duration:?}");
            assert!(view.marker_ticks.is_empty(), "{duration:?}");
            assert_eq!(
                view.empty_message.as_deref(),
                Some(EMPTY_CHAPTERS_MESSAGE),
                "{duration:?}"
            );
        }

        let idle = ChaptersView::project(
            &SessionSnapshot::default(),
            &[],
            false,
            ChapterDetection::Idle,
        );
        assert!(idle.markers.is_empty(), "no media, no markers");
    }

    #[test]
    fn bookmarks_project_names_ticks_and_privacy_state() {
        let snapshot = local_snapshot(Some(10.0), Some(100.0));
        let marks = vec![(25.0, Some("Key scene".to_owned())), (75.0, None)];

        let normal = ChaptersView::project(&snapshot, &marks, false, ChapterDetection::Idle);
        assert_eq!(normal.bookmarks.len(), 2);
        assert_eq!(normal.bookmarks[0].title, "Key scene");
        assert_eq!(
            normal.bookmarks[0].custom_title.as_deref(),
            Some("Key scene")
        );
        assert_eq!(normal.bookmarks[0].time_label, "00:25");
        assert_eq!(normal.bookmarks[1].title, DEFAULT_BOOKMARK_TITLE);
        assert_eq!(normal.bookmarks[1].custom_title, None);
        assert_eq!(normal.bookmark_ticks, vec![0.25, 0.75]);
        assert!(normal.can_add_bookmark);
        assert_eq!(normal.privacy_notice, None);

        let private = ChaptersView::project(&snapshot, &marks, true, ChapterDetection::Idle);
        assert!(!private.can_add_bookmark);
        assert!(private.private_session);
        assert_eq!(
            private.privacy_notice.as_deref(),
            Some(PRIVATE_BOOKMARKS_NOTICE)
        );
        assert_eq!(
            private.bookmarks.len(),
            2,
            "existing bookmarks remain readable in private session"
        );
    }

    #[test]
    fn streams_do_not_expose_bookmarks_and_have_stream_empty_message() {
        let snapshot = SessionSnapshot {
            status: Status::Playing,
            source: Some(MediaSource {
                kind: SourceKind::Url,
                location: "https://example.com/live.m3u8".to_owned(),
                path_bytes: None,
            }),
            time_pos: Some(12.0),
            ..SessionSnapshot::default()
        };
        let view = ChaptersView::project(&snapshot, &[(5.0, None)], false, ChapterDetection::Idle);
        assert!(!view.bookmarks_supported);
        assert!(!view.can_add_bookmark);
        assert!(view.bookmarks.is_empty());
        assert_eq!(view.bookmarks_heading, None);
        assert_eq!(
            view.empty_message.as_deref(),
            Some(EMPTY_CHAPTERS_MESSAGE),
            "one honest empty state for files and streams, as on Linux"
        );
        assert_eq!(
            view.empty_message.as_deref(),
            Some("No chapters in this media yet.")
        );
        let detection = view
            .detection
            .expect("a stream without chapters offers detection");
        assert_eq!(detection.title, DETECT_CHAPTERS_TITLE);
    }

    #[test]
    fn detection_section_follows_linux_for_chapterless_media_only() {
        let idle = ChaptersView::project(
            &local_snapshot(Some(4.0), Some(600.0)),
            &[],
            false,
            ChapterDetection::Idle,
        );
        assert_eq!(
            idle.detection,
            Some(DetectionRow {
                heading: "SCENE DETECTION".to_owned(),
                title: "Detect chapters".to_owned(),
                subtitle: Some("Scan for scene changes in the background".to_owned()),
                can_detect: true,
            })
        );
        assert_eq!(idle.markers.len(), 10, "detection sits above the markers");

        let states = [
            (
                ChapterDetection::Detecting { percent: 40 },
                "Detecting chapters… 40%",
            ),
            (ChapterDetection::Done { count: 7 }, "Detected 7 chapters"),
            (
                ChapterDetection::Unavailable,
                "Scene detection isn't available yet",
            ),
        ];
        for (state, title) in states {
            let view =
                ChaptersView::project(&local_snapshot(Some(1.0), Some(8.0)), &[], false, state);
            let row = view.detection.expect("chapterless media keeps the section");
            assert_eq!(
                (row.title.as_str(), row.subtitle, row.can_detect),
                (title, None, false)
            );
            assert_eq!(view.empty_message.as_deref(), Some(EMPTY_CHAPTERS_MESSAGE));
        }

        let mut chaptered = local_snapshot(Some(4.0), Some(600.0));
        chaptered.chapters = vec![Chapter {
            index: 0,
            time: 0.0,
            title: None,
        }];
        let view = ChaptersView::project(&chaptered, &[], false, ChapterDetection::Idle);
        assert_eq!(view.detection, None, "embedded chapters need no detection");
        let idle = ChaptersView::project(
            &SessionSnapshot::default(),
            &[],
            false,
            ChapterDetection::Idle,
        );
        assert_eq!(idle.detection, None, "no media, no detection");
        assert_eq!(idle.empty_message, None);
    }

    #[test]
    fn shell_input_projects_the_same_view_as_the_session_snapshot() {
        let mut snapshot = local_snapshot(Some(65.0), Some(180.0));
        snapshot.chapters = vec![
            Chapter {
                index: 0,
                time: 0.0,
                title: Some("Cold Open".to_owned()),
            },
            Chapter {
                index: 1,
                time: 60.0,
                title: Some("  ".to_owned()),
            },
        ];
        let marks = vec![(25.0, Some("Key scene".to_owned()))];
        let from_snapshot = ChaptersView::project(&snapshot, &marks, true, ChapterDetection::Idle);
        let from_shell = ChaptersView::from_input(&ChaptersInput {
            source: Some(SourceKind::Local),
            active: true,
            time_pos: Some(65.0),
            duration: Some(180.0),
            chapters: &snapshot.chapters,
            bookmarks: &marks,
            private_session: true,
            detection: ChapterDetection::Idle,
        });
        assert_eq!(from_shell, from_snapshot);
        assert_eq!(from_shell.chapters[1].title, "Chapter 2");
        assert_eq!(from_shell.current_index, Some(1));

        let loading = ChaptersView::from_input(&ChaptersInput {
            active: false,
            ..ChaptersInput {
                source: Some(SourceKind::Local),
                active: true,
                time_pos: Some(65.0),
                duration: Some(180.0),
                chapters: &snapshot.chapters,
                bookmarks: &marks,
                private_session: false,
                detection: ChapterDetection::Idle,
            }
        });
        assert!(!loading.can_previous && !loading.can_add_bookmark);
    }

    #[test]
    fn thumbnails_attach_to_chapter_rows_from_the_shell_cache() {
        let mut snapshot = local_snapshot(Some(1.0), Some(180.0));
        snapshot.chapters = vec![
            Chapter {
                index: 0,
                time: 0.0,
                title: None,
            },
            Chapter {
                index: 1,
                time: 60.0,
                title: None,
            },
        ];
        let mut view = ChaptersView::project(&snapshot, &[], false, ChapterDetection::Idle);
        assert!(view.chapters.iter().all(|row| row.thumbnail.is_none()));
        view.attach_thumbnails(|row| (row.time > 0.0).then(|| format!("/cache/{}.jpg", row.index)));
        assert_eq!(view.chapters[0].thumbnail, None, "no cached frame yet");
        assert_eq!(view.chapters[1].thumbnail.as_deref(), Some("/cache/1.jpg"));
    }

    #[test]
    fn detector_resets_per_media_and_reports_the_honest_outcome() {
        let mut detector = ChapterDetector::default();
        assert_eq!(detector.begin(), DetectOutcome::NoMedia);
        assert_eq!(detector.state(), ChapterDetection::Idle);

        detector.observe_source(Some("/media/a.mkv"));
        assert_eq!(
            detector.begin(),
            DetectOutcome::Unavailable {
                message: SCENE_DETECTION_UNAVAILABLE_MESSAGE
            }
        );
        assert_eq!(detector.state(), ChapterDetection::Unavailable);
        detector.observe_source(Some("/media/a.mkv"));
        assert_eq!(
            detector.state(),
            ChapterDetection::Unavailable,
            "same item keeps it"
        );

        assert_eq!(
            detector.state_for(Some("/media/a.mkv")),
            ChapterDetection::Unavailable
        );
        assert_eq!(
            detector.state_for(Some("/media/b.mkv")),
            ChapterDetection::Idle
        );
        detector.observe_source(Some("/media/b.mkv"));
        assert_eq!(
            detector.state(),
            ChapterDetection::Idle,
            "never leaks to the next file"
        );

        assert_eq!(detector.begin_with(true), DetectOutcome::Started);
        assert_eq!(detector.state(), ChapterDetection::Detecting { percent: 0 });
        assert_eq!(detector.begin_with(true), DetectOutcome::AlreadyRunning);
        detector.observe_source(None);
        assert_eq!(detector.state(), ChapterDetection::Idle);
    }
}
