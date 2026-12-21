//! Portable seek hover preview math, capability rules, and bounded
//! single-worker frame scheduling / caching state machine.
//!
//! Keeps thumbnail quantization, chapter matching, rapid-hover coalescing,
//! bounded LRU cache eviction, and stale-source rejection in pure Rust so every
//! shell shares the exact same contract.

use std::collections::{HashSet, VecDeque};

use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::{DynamicImage, imageops::FilterType};
use serde::{Deserialize, Serialize};

use crate::time_code;
use crate::youtube_storyboard_timeline::StoryboardTimeline;

/// Canonical decoded seek-preview thumbnail width in pixels.
pub const PREVIEW_THUMB_WIDTH: usize = 160;
/// Canonical decoded seek-preview thumbnail height in pixels.
pub const PREVIEW_THUMB_HEIGHT: usize = 90;
/// Maximum number of decoded preview frames retained per active source.
pub const DEFAULT_CACHE_CAPACITY: usize = 48;

/// What kind of hover preview the current source supports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewCapability {
    /// No media loaded or duration is unknown (live stream): hide the preview.
    #[default]
    Unavailable,
    /// Finite stream without a preview source: show timecode (+ chapter) only.
    TimeOnly,
    /// A locally cached frame (file decode or Jellyfin Trickplay). Keep the
    /// original wire spelling so shells can consume either through the same API.
    LocalThumbnail,
}

/// Lightweight chapter input for hover matching.
#[derive(Clone, Copy, Debug)]
pub struct PreviewChapter<'a> {
    pub index: usize,
    pub time: f64,
    pub title: Option<&'a str>,
}

/// Pure hover preview projection for one scrubber fraction.
#[derive(Clone, Debug, PartialEq)]
pub struct HoverProjection {
    pub visible: bool,
    pub capability: PreviewCapability,
    pub fraction: f64,
    pub time: f64,
    pub time_label: String,
    pub chapter_index: Option<usize>,
    pub chapter_title: Option<String>,
    pub thumbnail_time: Option<f64>,
}

/// Choose an adaptive thumbnail bucket size in seconds based on media duration.
/// Short clips get 1 s granularity so nearby chapters decode distinct frames;
/// long films stay at 10 s to avoid thrashing the decoder during scrubs.
#[must_use]
pub fn bucket_seconds(duration: f64) -> f64 {
    if !duration.is_finite() || duration <= 0.0 {
        return 1.0;
    }
    if duration <= 30.0 {
        1.0
    } else if duration <= 120.0 {
        2.0
    } else if duration <= 600.0 {
        5.0
    } else {
        10.0
    }
}

/// Quantize a hover timestamp onto the preview bucket grid and keep it strictly
/// inside the decodable range of `duration`.
#[must_use]
pub fn quantized_preview_time(seconds: f64, duration: f64) -> f64 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0.0;
    }
    let duration = if duration.is_finite() && duration > 0.0 {
        duration
    } else {
        seconds
    };
    let clamped = seconds.min(duration);
    let bucket = bucket_seconds(duration);
    let snapped = ((clamped / bucket).round() * bucket).clamp(0.0, duration);
    // Avoid sampling right on exact EOF where headless decoders can return EOF
    // instead of a final video frame.
    let safe_end = if duration > 0.5 {
        (duration - 0.2).max(0.0)
    } else {
        duration
    };
    snapped.min(safe_end)
}

/// Integer millisecond bucket key for a quantized preview timestamp.
#[must_use]
pub fn bucket_millis(seconds: f64) -> i64 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    (seconds * 1000.0).round() as i64
}

/// Determine what hover preview capability a source has.
#[must_use]
pub fn capability(
    has_media: bool,
    has_thumbnails: bool,
    duration: Option<f64>,
) -> PreviewCapability {
    if !has_media {
        return PreviewCapability::Unavailable;
    }
    let Some(duration) = duration.filter(|value| value.is_finite() && *value > 0.0) else {
        return PreviewCapability::Unavailable;
    };
    let _ = duration;
    if has_thumbnails {
        PreviewCapability::LocalThumbnail
    } else {
        PreviewCapability::TimeOnly
    }
}

/// Resolve the chapter containing `time` (the last chapter starting at or before `time`).
#[must_use]
pub fn chapter_at_time(chapters: &[PreviewChapter<'_>], time: f64) -> Option<(usize, String)> {
    if !time.is_finite() || time < 0.0 {
        return None;
    }
    let mut current = None;
    for chapter in chapters {
        if chapter.time.is_finite() && chapter.time <= time {
            current = Some(chapter);
        } else if chapter.time.is_finite() && chapter.time > time {
            break;
        }
    }
    current.map(|chapter| {
        let title = chapter
            .title
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Chapter {}", chapter.index + 1));
        (chapter.index, title)
    })
}

/// Project what the hover tooltip should display at `fraction` (`0..=1`) of `duration`.
#[must_use]
pub fn project_hover(
    has_media: bool,
    has_thumbnails: bool,
    duration: Option<f64>,
    chapters: &[PreviewChapter<'_>],
    fraction: f64,
) -> HoverProjection {
    let cap = capability(has_media, has_thumbnails, duration);
    let clamped_fraction = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let Some(duration) = duration.filter(|value| value.is_finite() && *value > 0.0) else {
        return HoverProjection {
            visible: false,
            capability: PreviewCapability::Unavailable,
            fraction: clamped_fraction,
            time: 0.0,
            time_label: "--:--".to_owned(),
            chapter_index: None,
            chapter_title: None,
            thumbnail_time: None,
        };
    };
    if cap == PreviewCapability::Unavailable {
        return HoverProjection {
            visible: false,
            capability: PreviewCapability::Unavailable,
            fraction: clamped_fraction,
            time: 0.0,
            time_label: "00:00".to_owned(),
            chapter_index: None,
            chapter_title: None,
            thumbnail_time: None,
        };
    }

    let time = (clamped_fraction * duration).clamp(0.0, duration);
    let (chapter_index, chapter_title) = match chapter_at_time(chapters, time) {
        Some((index, title)) => (Some(index), Some(title)),
        None => (None, None),
    };
    let thumbnail_time =
        (cap == PreviewCapability::LocalThumbnail).then(|| quantized_preview_time(time, duration));

    HoverProjection {
        visible: true,
        capability: cap,
        fraction: clamped_fraction,
        time,
        time_label: time_code::format_clock(time),
        chapter_index,
        chapter_title,
        thumbnail_time,
    }
}

/// Scale one preview cell into the canonical 160×90 BGRx surface, centred on
/// black when its aspect differs (a portrait or 4:3 storyboard, for example).
#[must_use]
pub fn bgrx_thumbnail(cell: &DynamicImage) -> Vec<u8> {
    let (width, height) = (PREVIEW_THUMB_WIDTH, PREVIEW_THUMB_HEIGHT);
    let cell = cell
        .resize(width as u32, height as u32, FilterType::Triangle)
        .into_rgb8();
    let x0 = (width - cell.width() as usize) / 2;
    let y0 = (height - cell.height() as usize) / 2;
    let mut pixels = vec![0; width * height * 4];
    for (x, y, rgb) in cell.enumerate_pixels() {
        let offset = ((y0 + y as usize) * width + x0 + x as usize) * 4;
        pixels[offset..offset + 3].copy_from_slice(&[rgb[2], rgb[1], rgb[0]]);
    }
    pixels
}

/// An opaque, one-shot Jellyfin handoff must never be opened as a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewSource {
    Local(PathBuf),
    Jellyfin(String),
    /// A YouTube storyboard plan, kept in memory only. `private` is part of the
    /// identity, so entering or leaving Private Session drops every cell.
    Storyboard {
        timeline: Arc<StoryboardTimeline>,
        private: bool,
    },
    /// The completed public replay of a stream, decoded like a local file
    /// while the stream keeps its own identity (#1357).
    Replay(PathBuf),
}

/// One scheduled thumbnail decode job bound to a source `generation`.
#[derive(Clone, Debug, PartialEq)]
pub struct PreviewJob {
    pub generation: u64,
    pub source: PreviewSource,
    pub key: String,
    pub time: f64,
}

/// Decision returned by [`PreviewScheduler::request`].
#[derive(Clone, Debug, PartialEq)]
pub enum PreviewScheduleDecision {
    /// Already decoded and present in the bounded cache.
    Cached { key: String },
    /// Previously failed for this source generation; degrade cleanly to time-only.
    Failed { key: String },
    /// Already being decoded right now.
    InFlight { generation: u64, key: String },
    /// Worker is idle; start decoding this job immediately.
    DecodeNow(PreviewJob),
    /// Worker is busy on another bucket; this latest target is queued (coalescing older pending probes).
    Queued { generation: u64, key: String },
}

/// Result returned by [`PreviewScheduler::complete`].
#[derive(Clone, Debug, PartialEq)]
pub enum PreviewCompletion {
    /// Source changed mid-request; pixels MUST be discarded and never cached or shown.
    Stale,
    /// Belongs to the active source generation.
    Applied {
        /// True when decoding succeeded and this key is still the currently hovered bucket.
        show_now: bool,
        /// Cache key evicted to maintain the bounded cache capacity, if any.
        evicted: Option<String>,
        /// Next coalesced pending job to start on the worker thread, if any.
        next: Option<PreviewJob>,
    },
}

/// Pure, bounded, single-worker preview-frame scheduler and cache index.
///
/// Guarantees:
/// - At most one decode is in flight at any instant.
/// - Rapid hovers coalesce: only the newest pending bucket is retained.
/// - Switching sources bumps `generation`, invalidates pending work, and causes
///   any in-flight decode from the previous source to return [`PreviewCompletion::Stale`].
/// - Cache keys stay bounded to `capacity` via FIFO/LRU eviction.
#[derive(Clone, Debug)]
pub struct PreviewScheduler {
    capacity: usize,
    generation: u64,
    source: Option<PreviewSource>,
    active_key: Option<String>,
    in_flight: Option<PreviewJob>,
    pending: Option<PreviewJob>,
    cached_order: VecDeque<String>,
    cached_set: HashSet<String>,
    failed: VecDeque<String>,
}

impl Default for PreviewScheduler {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_CAPACITY)
    }
}

impl PreviewScheduler {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            generation: 0,
            source: None,
            active_key: None,
            in_flight: None,
            pending: None,
            cached_order: VecDeque::new(),
            cached_set: HashSet::new(),
            failed: VecDeque::new(),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn source_path(&self) -> Option<&Path> {
        match self.source.as_ref()? {
            PreviewSource::Local(path) | PreviewSource::Replay(path) => Some(path),
            PreviewSource::Jellyfin(_) | PreviewSource::Storyboard { .. } => None,
        }
    }

    pub fn source(&self) -> Option<&PreviewSource> {
        self.source.as_ref()
    }

    pub fn active_key(&self) -> Option<&str> {
        self.active_key.as_deref()
    }

    pub fn is_cached(&self, key: &str) -> bool {
        self.cached_set.contains(key)
    }

    /// Build the canonical cache key for the current generation and timestamp.
    #[must_use]
    pub fn key_for_time(&self, time: f64) -> String {
        format!("g{}:t{}", self.generation, bucket_millis(time))
    }

    /// Switch the active local source (or `None` for idle / non-local streams).
    /// Returns the new generation when the source changed, or the unchanged
    /// generation if the same path stayed active.
    pub fn set_source(&mut self, source_path: Option<&Path>) -> u64 {
        self.set_preview_source(source_path.map(|path| PreviewSource::Local(path.to_owned())))
    }

    /// Every handoff and file has its own cache, including successive Jellyfin plays.
    pub fn set_preview_source(&mut self, source: Option<PreviewSource>) -> u64 {
        if self.source == source {
            return self.generation;
        }
        self.generation = self.generation.wrapping_add(1);
        self.source = source;
        self.active_key = None;
        self.in_flight = None;
        self.pending = None;
        self.cached_order.clear();
        self.cached_set.clear();
        self.failed.clear();
        self.generation
    }

    /// The pointer left the scrubber: stop requesting new pending work while
    /// keeping already-decoded cache entries warm for the active source.
    pub fn clear_hover(&mut self) {
        self.active_key = None;
        self.pending = None;
    }

    /// The worker dropped `job` before it started decoding it (the pointer left the
    /// scrubber). Nothing is in flight any more, so the next hover decodes at once;
    /// without this the scheduler would wait for a completion that never comes and
    /// queue every later hover behind it until the source changed (#1060).
    pub fn abandon(&mut self, job: &PreviewJob) {
        if self.in_flight.as_ref().is_some_and(|in_flight| {
            in_flight.generation == job.generation && in_flight.key == job.key
        }) {
            self.in_flight = None;
        }
    }

    /// Request a preview frame at quantized `time` seconds for the active source.
    pub fn request(&mut self, time: f64) -> Option<PreviewScheduleDecision> {
        let source = self.source.as_ref()?;
        let key = self.key_for_time(time);
        self.active_key = Some(key.clone());

        if self.cached_set.contains(&key) {
            self.pending = None;
            return Some(PreviewScheduleDecision::Cached { key });
        }
        if self.failed.contains(&key) {
            self.pending = None;
            return Some(PreviewScheduleDecision::Failed { key });
        }
        if self
            .in_flight
            .as_ref()
            .is_some_and(|job| job.key == key && job.generation == self.generation)
        {
            self.pending = None;
            return Some(PreviewScheduleDecision::InFlight {
                generation: self.generation,
                key,
            });
        }

        let job = PreviewJob {
            generation: self.generation,
            source: source.clone(),
            key: key.clone(),
            time,
        };
        if self.in_flight.is_none() {
            self.in_flight = Some(job.clone());
            Some(PreviewScheduleDecision::DecodeNow(job))
        } else {
            self.pending = Some(job);
            Some(PreviewScheduleDecision::Queued {
                generation: self.generation,
                key,
            })
        }
    }

    /// Record completion of a worker decode job.
    pub fn complete(&mut self, generation: u64, key: &str, succeeded: bool) -> PreviewCompletion {
        if generation != self.generation {
            return PreviewCompletion::Stale;
        }
        if self
            .in_flight
            .as_ref()
            .is_some_and(|job| job.key == key && job.generation == generation)
        {
            self.in_flight = None;
        }

        let mut evicted = None;
        if succeeded {
            if self.cached_set.insert(key.to_owned()) {
                self.cached_order.push_back(key.to_owned());
                if self.cached_order.len() > self.capacity
                    && let Some(oldest) = self.cached_order.pop_front()
                {
                    self.cached_set.remove(&oldest);
                    evicted = Some(oldest);
                }
            }
        } else if matches!(
            self.source,
            Some(PreviewSource::Local(_) | PreviewSource::Replay(_))
        ) {
            // A network failure is transient. The Trickplay source owns
            // its retry timer, so do not poison a tile for this entire film.
            if self.failed.len() == self.capacity {
                self.failed.pop_front();
            }
            self.failed.push_back(key.to_owned());
        }

        let show_now = succeeded && self.active_key.as_deref() == Some(key);

        let next = if self.in_flight.is_none() {
            self.pending.take().filter(|job| {
                job.generation == self.generation
                    && !self.cached_set.contains(&job.key)
                    && !self.failed.contains(&job.key)
            })
        } else {
            None
        };
        if let Some(ref next_job) = next {
            self.in_flight = Some(next_job.clone());
        }

        PreviewCompletion::Applied {
            show_now,
            evicted,
            next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_bucket_gives_fine_resolution_on_short_clips_and_10s_on_films() {
        assert_eq!(bucket_seconds(18.0), 1.0);
        assert_eq!(bucket_seconds(90.0), 2.0);
        assert_eq!(bucket_seconds(300.0), 5.0);
        assert_eq!(bucket_seconds(5400.0), 10.0);

        assert_eq!(quantized_preview_time(3.2, 18.0), 3.0);
        assert_eq!(quantized_preview_time(14.8, 18.0), 15.0);
        // Right edge clamps slightly inside duration so headless decode stays valid.
        assert!((quantized_preview_time(18.0, 18.0) - 17.8).abs() < 1e-9);
        assert_eq!(quantized_preview_time(124.0, 5400.0), 120.0);
    }

    #[test]
    fn project_hover_resolves_chapters_streams_and_unknown_duration() {
        let chapters = [
            PreviewChapter {
                index: 0,
                time: 0.0,
                title: Some("Cold Open"),
            },
            PreviewChapter {
                index: 1,
                time: 6.0,
                title: Some("Main Titles"),
            },
            PreviewChapter {
                index: 2,
                time: 12.0,
                title: None,
            },
        ];

        // Local file: thumbnail enabled + matching chapter.
        let local = project_hover(true, true, Some(18.0), &chapters, 15.0 / 18.0);
        assert!(local.visible);
        assert_eq!(local.capability, PreviewCapability::LocalThumbnail);
        assert_eq!(local.time_label, "00:15");
        assert_eq!(local.chapter_index, Some(2));
        assert_eq!(local.chapter_title.as_deref(), Some("Chapter 3"));
        assert_eq!(local.thumbnail_time, Some(15.0));

        // Finite stream: degrades honestly to time-only + chapter, no thumbnail.
        let stream = project_hover(true, false, Some(18.0), &chapters, 7.0 / 18.0);
        assert!(stream.visible);
        assert_eq!(stream.capability, PreviewCapability::TimeOnly);
        assert_eq!(stream.time_label, "00:07");
        assert_eq!(stream.chapter_title.as_deref(), Some("Main Titles"));
        assert_eq!(stream.thumbnail_time, None);

        // Unknown-duration / live stream: hidden, no broken preview.
        let live = project_hover(true, false, None, &chapters, 0.5);
        assert!(!live.visible);
        assert_eq!(live.capability, PreviewCapability::Unavailable);
        assert_eq!(live.thumbnail_time, None);
    }

    #[test]
    fn a_job_dropped_before_it_started_does_not_hold_back_later_hovers() {
        let mut scheduler = PreviewScheduler::new(8);
        scheduler.set_source(Some(Path::new("/media/clip.mkv")));
        let Some(PreviewScheduleDecision::DecodeNow(job)) = scheduler.request(3.0) else {
            panic!("the first hover decodes at once");
        };
        // The pointer leaves before the worker picked the job up.
        scheduler.clear_hover();
        scheduler.abandon(&job);
        assert!(
            matches!(
                scheduler.request(15.0),
                Some(PreviewScheduleDecision::DecodeNow(_))
            ),
            "the next hover decodes at once instead of waiting for the dropped job"
        );
        // A job that is not the one in flight changes nothing.
        scheduler.abandon(&job);
        assert!(matches!(
            scheduler.request(9.0),
            Some(PreviewScheduleDecision::Queued { .. })
        ));
    }

    #[test]
    fn rapid_hovers_coalesce_to_latest_and_stale_source_decodes_are_rejected() {
        let mut scheduler = PreviewScheduler::new(2);
        let gen1 = scheduler.set_source(Some(Path::new("/tmp/a.mkv")));

        // First hover starts immediately.
        let first = match scheduler.request(3.0) {
            Some(PreviewScheduleDecision::DecodeNow(job)) => job,
            other => panic!("expected DecodeNow, got {other:?}"),
        };
        assert_eq!(first.generation, gen1);

        // Two rapid hovers while first is in flight: only the newest (15.0) survives in pending.
        assert!(matches!(
            scheduler.request(9.0),
            Some(PreviewScheduleDecision::Queued { .. })
        ));
        let newest_key = match scheduler.request(15.0) {
            Some(PreviewScheduleDecision::Queued { key, .. }) => key,
            other => panic!("expected Queued, got {other:?}"),
        };

        // First job finishes: cached, not shown now (active moved to 15.0), promotes 15.0 directly.
        let done1 = scheduler.complete(first.generation, &first.key, true);
        let next = match done1 {
            PreviewCompletion::Applied {
                show_now: false,
                evicted: None,
                next: Some(job),
            } => job,
            other => panic!("expected Applied promoting latest hover, got {other:?}"),
        };
        assert_eq!(next.key, newest_key);
        assert_eq!(next.time, 15.0);

        // Switch source mid-request while 15.0 is still decoding!
        let gen2 = scheduler.set_source(Some(Path::new("/tmp/b.mkv")));
        assert_ne!(gen1, gen2);
        assert!(!scheduler.is_cached(&first.key));

        // Late completion from gen1 MUST be discarded as Stale.
        assert_eq!(
            scheduler.complete(next.generation, &next.key, true),
            PreviewCompletion::Stale
        );
        assert!(!scheduler.is_cached(&next.key));
    }

    #[test]
    fn jellyfin_handoffs_are_distinct_and_retry_a_failed_sheet() {
        let mut scheduler = PreviewScheduler::new(2);
        let first = scheduler.set_preview_source(Some(PreviewSource::Jellyfin("first".into())));
        assert!(scheduler.source_path().is_none());
        let Some(PreviewScheduleDecision::DecodeNow(job)) = scheduler.request(10.0) else {
            panic!("expected Jellyfin preview");
        };
        scheduler.complete(first, &job.key, false);
        assert!(matches!(
            scheduler.request(10.0),
            Some(PreviewScheduleDecision::DecodeNow(_))
        ));
        let second = scheduler.set_preview_source(Some(PreviewSource::Jellyfin("second".into())));
        assert_ne!(first, second);
        assert_eq!(
            scheduler.complete(first, &job.key, true),
            PreviewCompletion::Stale
        );
        assert!(!scheduler.is_cached(&job.key));
        assert_ne!(scheduler.key_for_time(10.0), job.key);
    }

    #[test]
    fn bounded_cache_evicts_oldest_entry() {
        let mut scheduler = PreviewScheduler::new(2);
        let generation = scheduler.set_source(Some(Path::new("/tmp/clip.mkv")));

        let j1 = match scheduler.request(1.0) {
            Some(PreviewScheduleDecision::DecodeNow(job)) => job,
            _ => panic!("expected DecodeNow"),
        };
        assert_eq!(
            scheduler.complete(generation, &j1.key, true),
            PreviewCompletion::Applied {
                show_now: true,
                evicted: None,
                next: None,
            }
        );

        let j2 = match scheduler.request(2.0) {
            Some(PreviewScheduleDecision::DecodeNow(job)) => job,
            _ => panic!("expected DecodeNow"),
        };
        assert_eq!(
            scheduler.complete(generation, &j2.key, true),
            PreviewCompletion::Applied {
                show_now: true,
                evicted: None,
                next: None,
            }
        );

        let j3 = match scheduler.request(3.0) {
            Some(PreviewScheduleDecision::DecodeNow(job)) => job,
            _ => panic!("expected DecodeNow"),
        };
        assert_eq!(
            scheduler.complete(generation, &j3.key, true),
            PreviewCompletion::Applied {
                show_now: true,
                evicted: Some(j1.key.clone()),
                next: None,
            }
        );
        assert!(!scheduler.is_cached(&j1.key));
        assert!(scheduler.is_cached(&j2.key));
        assert!(scheduler.is_cached(&j3.key));
    }
}
