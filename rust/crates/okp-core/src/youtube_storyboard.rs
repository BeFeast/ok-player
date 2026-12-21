//! YouTube's yt-dlp "sb" formats are contact sheets. Pick a single rendition,
//! group chapters by sheet, then download each needed image just once. Signed
//! image addresses stay in the resolver. Only individual JPEGs cross the ABI.
//!
//! The same sheets also give timeline hover previews: [`HoverStoryboard`] keeps
//! every cell of one rendition, and [`StoryboardPreview`] fetches each sheet at
//! most once per source into memory and returns 160×90 BGRx cells.
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fmt;
use std::io::Cursor;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageReader, RgbImage};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    seek_preview::{PREVIEW_THUMB_WIDTH, bgrx_thumbnail},
    url_poster,
    url_resolver::{MAX_STDOUT_BYTES, ResolvedChapter, extract_chapters},
    youtube_access::youtube_video_id,
};

const MAX_SHEETS: usize = 12;
/// Limit both decoded samples and the corresponding in-memory preview slots.
pub const MAX_FRAMES: usize = 128;
/// The most sheet addresses kept for hover. Ten hours of 2 s cells on YouTube's
/// usual 5×5 sheets is 720 sheets.
pub const MAX_HOVER_SHEETS: usize = 1024;
/// Decoded sheets kept per source. A hover sweep rarely leaves one or two.
const MAX_CACHED_SHEETS: usize = 3;
/// A rendition whose full sheet exceeds this is never fetched or decoded.
/// YouTube's largest (320×180 cells, 3×3) is about half a megapixel.
const MAX_SHEET_PIXELS: u64 = 4 * 1024 * 1024;
/// After a failed download, do not issue a request on every pointer move.
const RETRY_AFTER: Duration = Duration::from_secs(5);
/// Bound the untrusted Innertube spec before splitting it.
const MAX_SPEC_BYTES: usize = 64 * 1024;

/// A sheet address must belong to this video's storyboard on YouTube's image
/// host, so a reply can never point the worker at another host or scheme.
fn sheet_url<'a>(url: &'a str, prefix: &str) -> Option<&'a str> {
    (url.starts_with(prefix) && url.len() <= 4096 && !url.chars().any(char::is_whitespace))
        .then_some(url)
}

// The first cell often catches a fade from black. For other chapters try
// the sample just after the cut, unless it falls in the next chapter.
fn frame_index(start: f64, end: Option<f64>, fps: f64) -> Option<u32> {
    let position = start * fps;
    let inside = position.ceil().max(1.0);
    let frame = if end.is_some_and(|end| inside / fps < end) {
        inside
    } else {
        position.floor()
    };
    // A saturating cast could otherwise select the last representable cell.
    if !(0.0..=f64::from(u32::MAX)).contains(&frame) {
        return None;
    }
    Some(frame as u32)
}

/// Pair each original chapter start with a sample point in the completed replay.
/// The opening is often a fade. Stay inside short first chapters and never
/// change the seek target or the time used to identify the corresponding row.
pub fn replay_samples(starts: &[f64], duration: Option<f64>) -> Vec<(f64, f64)> {
    starts
        .iter()
        .copied()
        .filter(|time| time.is_finite() && *time >= 0.0)
        .take(MAX_FRAMES)
        .map(|time| {
            let sample = if time == 0.0 {
                let end = starts
                    .iter()
                    .copied()
                    .find(|t| t.is_finite() && *t > 0.0)
                    .or(duration.filter(|t| t.is_finite() && *t > 0.0));
                end.map_or(0.0, |t| (t * 0.5).min(1.5))
            } else {
                time
            };
            (time, sample)
        })
        .collect()
}

#[derive(Clone, PartialEq)]
pub struct Storyboard {
    width: u32,
    height: u32,
    sheets: Vec<Sheet>,
    hover: Option<HoverStoryboard>,
}

pub(crate) struct StoryboardFormat<'a> {
    pub format_id: Option<&'a str>,
    pub protocol: Option<&'a str>,
    pub width: Option<u64>,
    pub height: Option<u64>,
    pub columns: Option<u64>,
    pub rows: Option<u64>,
    pub fps: Option<f64>,
    pub fragments_len: usize,
    pub fragment_url: Box<dyn Fn(usize) -> Option<&'a str> + 'a>,
}

#[derive(Clone, PartialEq)]
struct Sheet {
    url: String,
    cells: Vec<(f64, u32, u32)>,
}

impl fmt::Debug for Storyboard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Storyboard")
            .field("sheets", &self.sheets.len())
            .field("hover", &self.hover)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChapterFrame {
    pub time: f64,
    pub jpeg: String,
}

impl Storyboard {
    /// Read the existing mpv ytdl_hook response, without resolving or opening
    /// another stream. A late response for an earlier item cannot supply URLs
    /// for the current item. Only the validated sheet plan survives this call.
    pub fn from_mpv_hook(page: &str, raw: &str) -> Option<Self> {
        let id = youtube_video_id(page)?;
        if raw.len() > MAX_STDOUT_BYTES {
            return None;
        }
        // A user-data property can be exposed as the string itself or the
        // JSON representation of an MPV_FORMAT_NODE containing that string.
        let entry: Value = match serde_json::from_str(raw).ok()? {
            Value::String(stdout) => serde_json::from_str(&stdout).ok()?,
            entry => entry,
        };
        if entry["id"].as_str()? != id
            || entry["is_live"].as_bool() == Some(true)
            || entry["live_status"].as_str() == Some("is_live")
        {
            return None;
        }
        Self::parse(page, &entry, &extract_chapters(entry.get("chapters")))
    }

    pub(crate) fn parse(page: &str, entry: &Value, chapters: &[ResolvedChapter]) -> Option<Self> {
        let formats = entry.get("formats")?.as_array()?;
        let duration = entry.get("duration").and_then(Value::as_f64);
        Self::parse_iter(
            page,
            duration,
            chapters,
            formats.iter().filter_map(|format| {
                let fragments = format.get("fragments")?.as_array()?;
                Some(StoryboardFormat {
                    format_id: format.get("format_id").and_then(Value::as_str),
                    protocol: format.get("protocol").and_then(Value::as_str),
                    width: format.get("width").and_then(Value::as_u64),
                    height: format.get("height").and_then(Value::as_u64),
                    columns: format.get("columns").and_then(Value::as_u64),
                    rows: format.get("rows").and_then(Value::as_u64),
                    fps: format.get("fps").and_then(Value::as_f64),
                    fragments_len: fragments.len(),
                    fragment_url: Box::new(move |idx| {
                        fragments.get(idx).and_then(|f| f["url"].as_str())
                    }),
                })
            }),
        )
    }

    pub(crate) fn parse_iter<'a>(
        page: &str,
        duration: Option<f64>,
        chapters: &[ResolvedChapter],
        formats: impl Iterator<Item = StoryboardFormat<'a>>,
    ) -> Option<Self> {
        let id = youtube_video_id(page)?;
        let prefix = format!("https://i.ytimg.com/sb/{id}/");
        let mut best_hover: Option<HoverStoryboard> = None;
        let mut best_plan: Option<Self> = None;
        for format in formats {
            if let Some(candidate) = HoverStoryboard::from_format(&format, &prefix, duration)
                && best_hover
                    .as_ref()
                    .is_none_or(|current| candidate.rank() < current.rank())
            {
                best_hover = Some(candidate);
            }
            if !chapters.is_empty()
                && let Some(candidate) = Self::rendition(&format, &prefix, chapters, duration)
                && best_plan.as_ref().is_none_or(|current| {
                    (candidate.width.abs_diff(160), candidate.sheets.len())
                        < (current.width.abs_diff(160), current.sheets.len())
                })
            {
                best_plan = Some(candidate);
            }
        }
        match best_plan {
            Some(plan) => Some(Self {
                hover: best_hover,
                ..plan
            }),
            None => Self::hover_only(best_hover?),
        }
    }

    fn hover_only(hover: HoverStoryboard) -> Option<Self> {
        Some(Self {
            width: 0,
            height: 0,
            sheets: Vec::new(),
            hover: Some(hover),
        })
    }

    /// Read `storyboards.playerStoryboardSpecRenderer.spec` from an Innertube
    /// `/youtubei/v1/player` reply: `base|w#h#count#cols#rows#interval#name#sigh|…`,
    /// one level per `|` after the base address. Every sheet address must stay on
    /// this video's `https://i.ytimg.com/sb/<id>/` storyboard, exactly as for the
    /// extractor's formats. The reply has no chapters, so only the hover grid is
    /// kept. `duration` (seconds) covers levels without an interval.
    pub fn parse_innertube_spec(page: &str, spec: &str, duration: Option<f64>) -> Option<Self> {
        if spec.len() > MAX_SPEC_BYTES {
            return None;
        }
        let id = youtube_video_id(page)?;
        let prefix = format!("https://i.ytimg.com/sb/{id}/");
        let mut levels = spec.split('|');
        let base = levels.next()?;
        let hover = levels
            .enumerate()
            .filter_map(|(level, args)| {
                HoverStoryboard::from_spec_level(base, level, args, &prefix, duration)
            })
            .min_by_key(HoverStoryboard::rank)?;
        Self::hover_only(hover)
    }

    /// The full grid of one rendition for timeline hover previews.
    #[must_use]
    pub fn hover(&self) -> Option<&HoverStoryboard> {
        self.hover.as_ref()
    }

    /// Whether this plan has cells for the chapter panel. A plan from a reply
    /// without chapters only serves hover previews.
    #[must_use]
    pub fn has_chapter_frames(&self) -> bool {
        !self.sheets.is_empty()
    }

    /// An Innertube spec carries no chapters, so its plan serves hover alone.
    /// Once the reply's chapters are known, pick their cells from the same
    /// validated hover grid, exactly as for an extractor `sb` format (#1129).
    /// A plan that already has chapter cells, or no hover grid, is unchanged.
    #[must_use]
    pub fn with_chapters(
        self,
        page: &str,
        chapters: &[ResolvedChapter],
        duration: Option<f64>,
    ) -> Self {
        if self.has_chapter_frames() || chapters.is_empty() {
            return self;
        }
        let (Some(hover), Some(id)) = (self.hover.as_ref(), youtube_video_id(page)) else {
            return self;
        };
        let prefix = format!("https://i.ytimg.com/sb/{id}/");
        let format = StoryboardFormat {
            format_id: Some("sb"),
            protocol: Some("mhtml"),
            width: Some(hover.width.into()),
            height: Some(hover.height.into()),
            columns: Some(hover.columns.into()),
            rows: Some(hover.rows.into()),
            fps: Some(1000.0 / f64::from(hover.interval_ms)),
            fragments_len: hover.sheets.len(),
            fragment_url: Box::new(|idx| hover.sheets.get(idx).map(String::as_str)),
        };
        let plan = Self::rendition(&format, &prefix, chapters, duration);
        drop(format);
        match plan {
            Some(plan) => Self {
                hover: self.hover,
                ..plan
            },
            None => self,
        }
    }

    fn rendition(
        format: &StoryboardFormat<'_>,
        prefix: &str,
        chapters: &[ResolvedChapter],
        duration: Option<f64>,
    ) -> Option<Self> {
        if !format.format_id?.starts_with("sb") || format.protocol? != "mhtml" {
            return None;
        }
        let dimension = |raw: Option<u64>, max: u32| {
            let n = u32::try_from(raw?).ok()?;
            (1..=max).contains(&n).then_some(n)
        };
        let width = dimension(format.width, 320)?;
        let height = dimension(format.height, 180)?;
        let columns = dimension(format.columns, 32)?;
        let rows = dimension(format.rows, 32)?;
        let fps = format.fps?;
        if !fps.is_finite() || fps <= 0.0 {
            return None;
        }
        let mut groups = BTreeMap::new();
        for (index, chapter) in chapters.iter().take(MAX_FRAMES).enumerate() {
            let end = chapters.get(index + 1).map(|next| next.start).or(duration);
            let Some(frame) = frame_index(chapter.start, end, fps) else {
                continue;
            };
            let sheet = frame / (columns * rows);
            let idx = sheet as usize;
            let url = if idx < format.fragments_len {
                (format.fragment_url)(idx).and_then(|url| sheet_url(url, prefix))
            } else {
                None
            };
            let Some(url) = url else {
                continue;
            };
            if groups.len() == MAX_SHEETS && !groups.contains_key(&sheet) {
                break;
            }
            let page = groups.entry(sheet).or_insert_with(|| Sheet {
                url: url.to_owned(),
                cells: Vec::new(),
            });
            page.cells
                .push((chapter.start, frame % columns, (frame / columns) % rows));
        }
        (!groups.is_empty()).then(|| Self {
            width,
            height,
            sheets: groups.into_values().collect(),
            hover: None,
        })
    }

    /// Resume after losing a local replay. Frames retain their original
    /// chapter times, so a complete sheet needs no second request.
    pub fn missing_frames(&self, available: &[ChapterFrame]) -> Option<Self> {
        let mut pending = self.clone();
        pending.sheets.retain_mut(|sheet| {
            sheet
                .cells
                .retain(|(time, _, _)| !available.iter().any(|frame| frame.time == *time));
            !sheet.cells.is_empty()
        });
        (!pending.sheets.is_empty()).then_some(pending)
    }

    /// Called on a worker after the panel requests frames. Check cancellation
    /// before *each* network request and before publishing its results.
    pub fn fetch(&self, active: impl Fn() -> bool, publish: impl Fn(Vec<ChapterFrame>)) {
        self.fetch_jpegs(active, |frames| {
            publish(
                frames
                    .into_iter()
                    .map(|(time, jpeg)| ChapterFrame {
                        time,
                        jpeg: STANDARD.encode(jpeg),
                    })
                    .collect(),
            );
        });
    }

    /// Native shells can receive the JPEG bytes directly, in batches of one
    /// sheet, without going through the session's JSON / base64 encoding.
    pub fn fetch_jpegs(&self, active: impl Fn() -> bool, publish: impl Fn(Vec<(f64, Vec<u8>)>)) {
        for sheet in &self.sheets {
            if !active() {
                break;
            }
            let Ok(bytes) = url_poster::fetch_image(&sheet.url, 0) else {
                continue;
            };
            if !active() {
                break;
            }
            let frames = self.split(sheet, &bytes);
            if !frames.is_empty() && active() {
                publish(frames);
            }
        }
    }

    fn split(&self, sheet: &Sheet, bytes: &[u8]) -> Vec<(f64, Vec<u8>)> {
        let Ok(decoded) = url_poster::decode_image(bytes) else {
            return Vec::new();
        };
        let (w, h) = (self.width, self.height);
        sheet
            .cells
            .iter()
            .filter_map(|&(time, col, row)| {
                if (col + 1) * w > decoded.width() || (row + 1) * h > decoded.height() {
                    return None;
                }
                let image = decoded.crop_imm(col * w, row * h, w, h).to_rgb8();
                let mut data = Vec::new();
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 85)
                    .encode_image(&image)
                    .ok()?;
                Some((time, data))
            })
            .collect()
    }
}

/// Every cell of one storyboard rendition, in playback order. Cell `n` shows
/// the frame at `n × interval`; sheets hold `columns × rows` cells row by row,
/// and only the last one may be shorter. Debug output never shows addresses.
#[derive(Clone, PartialEq, Eq)]
pub struct HoverStoryboard {
    width: u32,
    height: u32,
    columns: u32,
    rows: u32,
    count: u32,
    interval_ms: u32,
    sheets: Vec<String>,
}

impl fmt::Debug for HoverStoryboard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HoverStoryboard")
            .field("cell", &(self.width, self.height))
            .field("grid", &(self.columns, self.rows))
            .field("count", &self.count)
            .field("interval_ms", &self.interval_ms)
            .field("sheets", &self.sheets.len())
            .finish()
    }
}

impl HoverStoryboard {
    /// Bound every untrusted dimension before any multiplication, download or
    /// decode. `count` is clamped to the cells the sheet addresses can hold.
    fn new(
        (width, height): (u32, u32),
        (columns, rows): (u32, u32),
        count: u64,
        interval_ms: u64,
        mut sheets: Vec<String>,
    ) -> Option<Self> {
        if !(1..=320).contains(&width)
            || !(1..=180).contains(&height)
            || !(1..=32).contains(&columns)
            || !(1..=32).contains(&rows)
            || u64::from(width * columns) * u64::from(height * rows) > MAX_SHEET_PIXELS
            || sheets.is_empty()
            || count == 0
        {
            return None;
        }
        let interval_ms = u32::try_from(interval_ms).ok().filter(|ms| *ms > 0)?;
        sheets.truncate(MAX_HOVER_SHEETS);
        let capacity = sheets.len() as u64 * u64::from(columns * rows);
        Some(Self {
            width,
            height,
            columns,
            rows,
            count: u32::try_from(count.min(capacity)).ok()?,
            interval_ms,
            sheets,
        })
    }

    /// Prefer cells at least 160 px wide (one tooltip at 2x), then the closest
    /// to it, then the shortest interval.
    fn rank(&self) -> (bool, u32, u32) {
        let target = PREVIEW_THUMB_WIDTH as u32;
        (
            self.width < target,
            self.width.abs_diff(target),
            self.interval_ms,
        )
    }

    /// One yt-dlp `sb*` format. A single unusable fragment rejects the format:
    /// skipping it would shift every later sheet onto the wrong times.
    fn from_format(
        format: &StoryboardFormat<'_>,
        prefix: &str,
        duration: Option<f64>,
    ) -> Option<Self> {
        if !format.format_id?.starts_with("sb") || format.protocol? != "mhtml" {
            return None;
        }
        let dimension = |raw: Option<u64>| u32::try_from(raw?).ok();
        let fps = format.fps?;
        if !fps.is_finite() || fps <= 0.0 {
            return None;
        }
        let interval = (1000.0 / fps).round();
        if !(1.0..=f64::from(u32::MAX)).contains(&interval) {
            return None;
        }
        let sheets = (0..format.fragments_len.min(MAX_HOVER_SHEETS))
            .map(|idx| sheet_url((format.fragment_url)(idx)?, prefix).map(str::to_owned))
            .collect::<Option<Vec<_>>>()?;
        let count = duration
            .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
            .map(|seconds| (seconds * 1000.0 / interval).ceil())
            .filter(|frames| *frames < u64::MAX as f64)
            .map_or(u64::MAX, |frames| frames as u64);
        Self::new(
            (dimension(format.width)?, dimension(format.height)?),
            (dimension(format.columns)?, dimension(format.rows)?),
            count,
            interval as u64,
            sheets,
        )
    }

    /// One `w#h#count#cols#rows#interval#name#sigh` level of an Innertube spec.
    /// `$L` is the level index, `$N` its name and `$M` the sheet number.
    fn from_spec_level(
        base: &str,
        level: usize,
        args: &str,
        prefix: &str,
        duration: Option<f64>,
    ) -> Option<Self> {
        let fields: Vec<&str> = args.split('#').collect();
        let [width, height, count, columns, rows, interval, name, sigh] = fields[..] else {
            return None;
        };
        let number = |text: &str| text.parse::<u32>().ok();
        let token = |text: &str| {
            !text.is_empty()
                && text.len() <= 512
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"$-_=.~%".contains(&b))
        };
        let (width, height, columns, rows) = (
            number(width)?,
            number(height)?,
            number(columns)?,
            number(rows)?,
        );
        let count = number(count)?;
        if !token(name) || !token(sigh) || columns == 0 || rows == 0 || count == 0 {
            return None;
        }
        let interval_ms = match number(interval)? {
            0 => {
                // The single-sheet fallback level spreads its cells evenly.
                let seconds = duration.filter(|t| t.is_finite() && *t > 0.0)?;
                (seconds * 1000.0 / f64::from(count)).round() as u64
            }
            ms => u64::from(ms),
        };
        let per_sheet = u64::from(columns.min(32)) * u64::from(rows.min(32));
        let sheet_count = u64::from(count)
            .div_ceil(per_sheet)
            .min(MAX_HOVER_SHEETS as u64);
        // Without `$M` every sheet would have the same address.
        if sheet_count > 1 && !name.contains("$M") {
            return None;
        }
        let template = format!(
            "{}&sigh={sigh}",
            base.replace("$L", &level.to_string()).replace("$N", name)
        );
        let sheets = (0..sheet_count)
            .map(|sheet| {
                let url = template.replace("$M", &sheet.to_string());
                sheet_url(&url, prefix).map(str::to_owned)
            })
            .collect::<Option<Vec<_>>>()?;
        Self::new(
            (width, height),
            (columns, rows),
            u64::from(count),
            interval_ms,
            sheets,
        )
    }

    fn frame(&self, seconds: f64) -> Option<u32> {
        if !seconds.is_finite() || seconds < 0.0 {
            return None;
        }
        // The epsilon keeps a cell's own start time from rounding into the
        // previous cell. Past the last cell, hover keeps showing the last one.
        let index = ((seconds * 1000.0 + 1e-6) / f64::from(self.interval_ms)).floor();
        Some((index.min(f64::from(u32::MAX)) as u32).min(self.count - 1))
    }

    /// The start of the cell that shows `seconds`. Every pointer position in
    /// one cell maps to the same time, so hovering within it reuses one frame.
    #[must_use]
    pub fn tile_time(&self, seconds: f64) -> Option<f64> {
        let frame = self.frame(seconds)?;
        Some(f64::from(frame) * f64::from(self.interval_ms) / 1000.0)
    }

    /// Accept a decoded sheet only when it can hold whole cells of this grid.
    fn fits(&self, sheet_width: u32, sheet_height: u32) -> bool {
        (self.width..=self.width * self.columns).contains(&sheet_width)
            && (self.height..=self.height * self.rows).contains(&sheet_height)
    }

    fn crop(&self, sheet: &RgbImage, cell: u32) -> Option<Vec<u8>> {
        let left = (cell % self.columns) * self.width;
        let top = (cell / self.columns) * self.height;
        if left + self.width > sheet.width() || top + self.height > sheet.height() {
            return None;
        }
        let tile = image::imageops::crop_imm(sheet, left, top, self.width, self.height).to_image();
        Some(bgrx_thumbnail(&DynamicImage::ImageRgb8(tile)))
    }
}

type SheetFetch = dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync;

#[derive(Default)]
struct SheetCache {
    /// Most recently used last.
    sheets: VecDeque<(u32, RgbImage)>,
    unusable: HashSet<u32>,
    retry_after: Option<Instant>,
}

/// Hover frames for one public YouTube page. Sheets are fetched on the preview
/// worker, at most once each while they stay among the few decoded in memory,
/// and are never written to disk. Dropping the value drops every sheet, so a
/// new source or Private Session starts with an empty cache.
pub struct StoryboardPreview {
    page: String,
    board: HoverStoryboard,
    fetch: Box<SheetFetch>,
    cache: Mutex<SheetCache>,
}

impl PartialEq for StoryboardPreview {
    fn eq(&self, other: &Self) -> bool {
        self.page == other.page && self.board == other.board
    }
}

impl Eq for StoryboardPreview {}

impl fmt::Debug for StoryboardPreview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoryboardPreview")
            .field("board", &self.board)
            .finish_non_exhaustive()
    }
}

impl StoryboardPreview {
    /// Download sheets the way chapter frames are downloaded: no cookies, no
    /// redirects, the thumbnail size and time limits.
    #[must_use]
    pub fn new(page: &str, board: HoverStoryboard) -> Self {
        Self::with_fetcher(page, board, |url| url_poster::fetch_image(url, 0).ok())
    }

    /// [`Self::new`] with another sheet download (tests serve a synthetic sheet).
    #[doc(hidden)]
    #[must_use]
    pub fn with_fetcher(
        page: &str,
        board: HoverStoryboard,
        fetch: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            page: page.to_owned(),
            board,
            fetch: Box::new(fetch),
            cache: Mutex::default(),
        }
    }

    /// The page this storyboard belongs to.
    #[must_use]
    pub fn page(&self) -> &str {
        &self.page
    }

    /// See [`HoverStoryboard::tile_time`]. Never performs I/O.
    #[must_use]
    pub fn tile_time(&self, seconds: f64) -> Option<f64> {
        self.board.tile_time(seconds)
    }

    /// Preview worker only. The cell showing `seconds` as a 160×90 BGRx
    /// surface, like the local decoder and Jellyfin Trickplay return.
    pub fn frame(&self, seconds: f64) -> Option<Vec<u8>> {
        let frame = self.board.frame(seconds)?;
        let per_sheet = self.board.columns * self.board.rows;
        let (index, cell) = (frame / per_sheet, frame % per_sheet);
        {
            let mut cache = self.cache();
            if let Some(position) = cache.sheets.iter().position(|(i, _)| *i == index) {
                let entry = cache.sheets.remove(position)?;
                let pixels = self.board.crop(&entry.1, cell);
                cache.sheets.push_back(entry);
                return pixels;
            }
            if cache.unusable.contains(&index)
                || cache
                    .retry_after
                    .is_some_and(|until| until > Instant::now())
            {
                return None;
            }
        }
        // Download without holding the cache lock.
        let url = self.board.sheets.get(index as usize)?;
        let Some(bytes) = (self.fetch)(url) else {
            self.cache().retry_after = Some(Instant::now() + RETRY_AFTER);
            return None;
        };
        let mut cache = self.cache();
        let Some(sheet) = self.decode(&bytes) else {
            cache.unusable.insert(index);
            return None;
        };
        let pixels = self.board.crop(&sheet, cell);
        cache.sheets.push_back((index, sheet));
        while cache.sheets.len() > MAX_CACHED_SHEETS {
            cache.sheets.pop_front();
        }
        pixels
    }

    /// Read the dimensions first, so an oversized image is never decoded.
    fn decode(&self, bytes: &[u8]) -> Option<RgbImage> {
        let (width, height) = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .ok()?
            .into_dimensions()
            .ok()?;
        if !self.board.fits(width, height) {
            return None;
        }
        let decoded = url_poster::decode_image(bytes).ok()?;
        (decoded.width() == width && decoded.height() == height).then(|| decoded.into_rgb8())
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, SheetCache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::url_resolver::parse_yt_dlp_json;

    fn resolve(origin: &str) -> Option<Storyboard> {
        let json = serde_json::json!({
            "url":"https://example.org/talk.mp4", "duration":12,
            "chapters":[{"start_time":0}, {"start_time":2}, {"start_time":4}],
            "formats":[{"format_id":"sb1","protocol":"mhtml","width":16,"height":8,
                "rows":1,"columns":2,"fps":0.5,
                "fragments":[{"url":format!("{origin}/M0.jpg?sig=secret")},
                             {"url":format!("{origin}/M1.jpg?sig=secret")}]}]
        });
        parse_yt_dlp_json(&json.to_string(), "https://youtu.be/0123456789a")
            .unwrap()
            .storyboard
    }

    const SPEC_BASE: &str = "https://i.ytimg.com/sb/0123456789a/storyboard3_L$L/$N.jpg?sqp=fixture";

    fn spec(levels: &[&str]) -> String {
        std::iter::once(SPEC_BASE)
            .chain(levels.iter().copied())
            .collect::<Vec<_>>()
            .join("|")
    }

    fn innertube(levels: &[&str], duration: Option<f64>) -> Option<HoverStoryboard> {
        Storyboard::parse_innertube_spec("https://youtu.be/0123456789a", &spec(levels), duration)
            .map(|board| {
                assert!(!board.has_chapter_frames());
                board
                    .hover
                    .expect("a spec storyboard always has a hover grid")
            })
    }

    /// Two sheets of 2×1 cells of 160×90: red | green, then blue | white.
    fn board(urls: [&str; 2]) -> HoverStoryboard {
        HoverStoryboard::new((160, 90), (2, 1), 4, 2000, urls.map(str::to_owned).to_vec()).unwrap()
    }

    fn sheet_jpeg(left: [u8; 3], right: [u8; 3]) -> Vec<u8> {
        let image = image::RgbImage::from_fn(320, 90, |x, _| {
            image::Rgb(if x < 160 { left } else { right })
        });
        let mut data = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 95)
            .encode_image(&image)
            .unwrap();
        data
    }

    const RED: [u8; 3] = [255, 0, 0];
    const GREEN: [u8; 3] = [0, 255, 0];
    const BLUE: [u8; 3] = [0, 0, 255];
    const WHITE: [u8; 3] = [255, 255, 255];

    /// The centre pixel of a 160×90 BGRx frame, as RGB.
    fn centre_rgb(frame: &[u8]) -> [u8; 3] {
        assert_eq!(
            frame.len(),
            crate::seek_preview::PREVIEW_THUMB_WIDTH
                * crate::seek_preview::PREVIEW_THUMB_HEIGHT
                * 4
        );
        let offset = (45 * crate::seek_preview::PREVIEW_THUMB_WIDTH + 80) * 4;
        [frame[offset + 2], frame[offset + 1], frame[offset]]
    }

    fn close_to(actual: [u8; 3], expected: [u8; 3]) -> bool {
        actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) < 24)
    }

    #[test]
    fn innertube_spec_picks_the_160_px_level_and_signs_every_sheet_address() {
        let hover = innertube(
            &[
                "48#27#100#10#10#0#default#rs$a0",
                "80#45#60#10#10#2000#M$M#rs$a1",
                "160#90#60#5#5#2000#M$M#rs$a2",
                "320#180#60#3#3#2000#M$M#rs$a3",
            ],
            Some(120.0),
        )
        .unwrap();
        assert_eq!((hover.width, hover.height), (160, 90));
        assert_eq!((hover.columns, hover.rows, hover.count), (5, 5, 60));
        assert_eq!(
            hover.sheets,
            (0..3)
                .map(|m| format!(
                    "https://i.ytimg.com/sb/0123456789a/storyboard3_L2/M{m}.jpg?sqp=fixture&sigh=rs$a2"
                ))
                .collect::<Vec<_>>()
        );
        assert!(!format!("{hover:?}").contains("sigh"));
        // Only the single-sheet level: its cells spread evenly over the duration.
        let fallback = innertube(&["48#27#100#10#10#0#default#rs$a0"], Some(50.0)).unwrap();
        assert_eq!(fallback.interval_ms, 500);
        assert_eq!(
            fallback.sheets,
            [
                "https://i.ytimg.com/sb/0123456789a/storyboard3_L0/default.jpg?sqp=fixture&sigh=rs$a0"
            ]
        );
        assert!(innertube(&["48#27#100#10#10#0#default#rs$a0"], None).is_none());
    }

    #[test]
    fn innertube_spec_rejects_untrusted_addresses_and_malformed_levels() {
        let good = "160#90#60#5#5#2000#M$M#rs$ok";
        assert!(innertube(&[good], None).is_some());
        for base in [
            "https://i.ytimg.com.evil.example/sb/0123456789a/L$L/$N.jpg?x",
            "https://i.ytimg.com@evil.example/sb/0123456789a/L$L/$N.jpg?x",
            "http://i.ytimg.com/sb/0123456789a/L$L/$N.jpg?x",
            "file:///etc/sb/0123456789a/L$L/$N.jpg?x",
            "https://i.ytimg.com/sb/1123456789a/L$L/$N.jpg?x",
            "https://i.ytimg.com/sb/0123456789a/L$L/$N .jpg?x",
            "",
        ] {
            let spec = format!("{base}|{good}");
            assert!(
                Storyboard::parse_innertube_spec("https://youtu.be/0123456789a", &spec, None)
                    .is_none(),
                "{base}"
            );
        }
        for level in [
            "160#90#60#5#5#2000#M$M",
            "160#90#60#5#5#2000#M$M#rs$ok#extra",
            "160#90#sixty#5#5#2000#M$M#rs$ok",
            "4096#90#60#5#5#2000#M$M#rs$ok",
            "160#90#60#0#5#2000#M$M#rs$ok",
            "160#90#60#5#64#2000#M$M#rs$ok",
            "160#90#0#5#5#2000#M$M#rs$ok",
            "160#90#60#5#5#-1#M$M#rs$ok",
            "160#90#60#5#5#2000#default#rs$ok",
            "160#90#60#5#5#2000#M$M#rs&evil=1",
            "160#90#60#5#5#2000#../../x$M#rs$ok",
            "160#90#60#5#5#2000#M$M#",
        ] {
            assert!(innertube(&[level], Some(120.0)).is_none(), "{level}");
        }
        assert!(
            Storyboard::parse_innertube_spec("https://example.org/watch", &spec(&[good]), None)
                .is_none()
        );
        let huge = spec(&[good; 4000]);
        assert!(
            Storyboard::parse_innertube_spec("https://youtu.be/0123456789a", &huge, None).is_none()
        );
        // A long video keeps a bounded number of sheet addresses.
        let long = innertube(&["160#90#4000000#5#5#2000#M$M#rs$ok"], None).unwrap();
        assert_eq!(long.sheets.len(), MAX_HOVER_SHEETS);
        assert_eq!(long.count as usize, MAX_HOVER_SHEETS * 25);
    }

    #[test]
    fn extractor_formats_offer_hover_cells_even_without_chapters() {
        let json = serde_json::json!({
            "url":"https://example.org/talk.mp4", "duration":7,
            "formats":[
                {"format_id":"sb1","protocol":"mhtml","width":80,"height":45,
                 "rows":1,"columns":2,"fps":0.5,
                 "fragments":[{"url":"https://i.ytimg.com/sb/0123456789a/L1/M0.jpg"},
                              {"url":"https://i.ytimg.com/sb/0123456789a/L1/M1.jpg"}]},
                {"format_id":"sb0","protocol":"mhtml","width":160,"height":90,
                 "rows":1,"columns":2,"fps":0.5,
                 "fragments":[{"url":"https://i.ytimg.com/sb/0123456789a/L0/M0.jpg?sigh=x"},
                              {"url":"https://i.ytimg.com/sb/0123456789a/L0/M1.jpg?sigh=x"}]}]
        });
        let board = parse_yt_dlp_json(&json.to_string(), "https://youtu.be/0123456789a")
            .unwrap()
            .storyboard
            .expect("a storyboard without chapters still serves hover");
        assert!(!board.has_chapter_frames());
        assert!(board.missing_frames(&[]).is_none(), "no chapter fetch");
        let hover = board.hover().unwrap();
        assert_eq!(hover.width, 160);
        // 7 s at one cell per 2 s is four cells, all on the two sheets.
        assert_eq!(hover.count, 4);
        assert_eq!(hover.tile_time(7.0), Some(6.0));

        // A single foreign fragment would shift later sheets: reject the format.
        let mut foreign = json.clone();
        foreign["formats"][1]["fragments"][1]["url"] = "https://evil.example/M1.jpg".into();
        let board = parse_yt_dlp_json(&foreign.to_string(), "https://youtu.be/0123456789a")
            .unwrap()
            .storyboard
            .unwrap();
        assert_eq!(board.hover().unwrap().width, 80);
    }

    #[test]
    fn hover_times_snap_to_the_start_of_their_cell_and_clamp_at_the_end() {
        let hover = board([
            "https://i.ytimg.com/sb/0123456789a/M0",
            "https://i.ytimg.com/sb/0123456789a/M1",
        ]);
        assert_eq!(hover.tile_time(0.0), Some(0.0));
        assert_eq!(hover.tile_time(1.999), Some(0.0));
        assert_eq!(hover.tile_time(2.0), Some(2.0));
        assert_eq!(hover.tile_time(5.0), Some(4.0));
        assert_eq!(hover.tile_time(3600.0), Some(6.0));
        // Asking for a cell's own start time must not round into the previous one.
        for frame in 0..4 {
            let start = hover.tile_time(f64::from(frame) * 2.0).unwrap();
            assert_eq!(hover.frame(start), Some(frame));
        }
        assert_eq!(hover.tile_time(-1.0), None);
        assert_eq!(hover.tile_time(f64::NAN), None);
        assert_eq!(hover.tile_time(f64::INFINITY), None);
    }

    #[test]
    fn each_sheet_is_fetched_once_and_cells_become_160x90_bgrx() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&requests);
        let preview = StoryboardPreview::with_fetcher(
            "https://youtu.be/0123456789a",
            board(["sheet-0", "sheet-1"]),
            move |url| {
                log.lock().unwrap().push(url.to_owned());
                Some(match url {
                    "sheet-0" => sheet_jpeg(RED, GREEN),
                    _ => sheet_jpeg(BLUE, WHITE),
                })
            },
        );
        assert!(close_to(centre_rgb(&preview.frame(0.5).unwrap()), RED));
        assert!(close_to(centre_rgb(&preview.frame(2.0).unwrap()), GREEN));
        assert_eq!(*requests.lock().unwrap(), ["sheet-0"]);
        assert!(close_to(centre_rgb(&preview.frame(4.0).unwrap()), BLUE));
        assert!(close_to(centre_rgb(&preview.frame(7.0).unwrap()), WHITE));
        assert!(close_to(centre_rgb(&preview.frame(1.0).unwrap()), RED));
        assert_eq!(*requests.lock().unwrap(), ["sheet-0", "sheet-1"]);

        // An outage is not retried on every pointer move.
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let offline = StoryboardPreview::with_fetcher("p", board(["a", "b"]), move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            None
        });
        assert!(offline.frame(0.0).is_none());
        assert!(offline.frame(4.0).is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn corrupt_or_oversized_sheets_degrade_to_no_frame_without_refetching() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let preview =
            StoryboardPreview::with_fetcher("p", board(["corrupt", "huge"]), move |url| {
                counted.fetch_add(1, Ordering::SeqCst);
                if url == "corrupt" {
                    return Some(b"not an image".to_vec());
                }
                // Twice the declared sheet: never decoded.
                let image = image::RgbImage::new(640, 180);
                let mut data = Vec::new();
                image::codecs::jpeg::JpegEncoder::new(&mut data)
                    .encode_image(&image)
                    .unwrap();
                Some(data)
            });
        for _ in 0..3 {
            assert!(preview.frame(0.0).is_none());
            assert!(preview.frame(4.0).is_none());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_short_last_sheet_serves_its_cells_and_refuses_missing_ones() {
        let hover = HoverStoryboard::new((160, 90), (2, 2), 3, 1000, vec!["s".to_owned()]).unwrap();
        // Only the first row was produced: 320×90.
        let preview = StoryboardPreview::with_fetcher("p", hover, |_| Some(sheet_jpeg(RED, GREEN)));
        assert!(close_to(centre_rgb(&preview.frame(1.0).unwrap()), GREEN));
        assert!(preview.frame(2.0).is_none());
        assert!(close_to(centre_rgb(&preview.frame(0.0).unwrap()), RED));
    }

    /// The default download goes through the thumbnail client: a loopback
    /// server sees one request per sheet, however often the cells are hovered.
    #[test]
    fn the_default_fetcher_downloads_a_sheet_over_http_once() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&served);
        let body = sheet_jpeg(BLUE, RED);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buffer[..n]),
                    }
                }
                count.fetch_add(1, Ordering::SeqCst);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        let url = format!("http://127.0.0.1:{port}/sb/M0.jpg?sigh=private");
        let preview = StoryboardPreview::new(
            "https://youtu.be/0123456789a",
            board([url.as_str(), url.as_str()]),
        );
        assert!(close_to(centre_rgb(&preview.frame(0.0).unwrap()), BLUE));
        assert!(close_to(centre_rgb(&preview.frame(3.0).unwrap()), RED));
        assert!(close_to(centre_rgb(&preview.frame(0.2).unwrap()), BLUE));
        assert_eq!(served.load(Ordering::SeqCst), 1);
        assert!(!format!("{preview:?}").contains("private"));
    }

    #[test]
    fn groups_chapters_by_sheet_and_crops_the_cell_for_each_timestamp() {
        let board = resolve("https://i.ytimg.com/sb/0123456789a/storyboard3_L1").unwrap();
        assert_eq!(board.sheets.len(), 2);
        assert_eq!(board.sheets[0].cells, [(0.0, 0, 0), (2.0, 1, 0)]);
        assert_eq!(board.sheets[1].cells, [(4.0, 0, 0)]);
        let image = image::RgbImage::from_fn(32, 8, |x, _| {
            if x < 16 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 255, 0])
            }
        });
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        let output = board.split(&board.sheets[0], bytes.get_ref());
        assert_eq!(output.len(), 2);
        let rgb = |frame: &(f64, Vec<u8>)| {
            image::load_from_memory(&frame.1)
                .unwrap()
                .to_rgb8()
                .get_pixel(2, 2)
                .0
        };
        assert!(rgb(&output[0])[0] > 245);
        assert!(rgb(&output[1])[1] > 245);
        assert!(board.split(&board.sheets[0], b"corrupt").is_empty());
    }

    /// #1129: an Innertube plan has no chapters of its own. Given the reply's
    /// chapters it picks their cells from the hover grid, sheet by sheet, and
    /// crops the right cell for each chapter.
    #[test]
    fn spec_chapters_resolve_to_cells_of_the_hover_grid() {
        let page = "https://youtu.be/0123456789a";
        let parse = || {
            Storyboard::parse_innertube_spec(
                page,
                &spec(&["160#90#60#5#5#2000#M$M#rs$a"]),
                Some(120.0),
            )
            .unwrap()
        };
        let chapters = [0.0, 30.0, 60.0, 100.0].map(|start| ResolvedChapter { start, title: None });
        let board = parse().with_chapters(page, &chapters, Some(120.0));
        assert!(board.has_chapter_frames());
        assert_eq!((board.width, board.height), (160, 90));
        let sheet = |n: u32| {
            format!(
                "https://i.ytimg.com/sb/0123456789a/storyboard3_L0/M{n}.jpg?sqp=fixture&sigh=rs$a"
            )
        };
        let plan: Vec<_> = board
            .sheets
            .iter()
            .map(|s| (s.url.clone(), s.cells.clone()))
            .collect();
        assert_eq!(
            plan,
            [
                (sheet(0), vec![(0.0, 1, 0), (30.0, 0, 3)]),
                (sheet(1), vec![(60.0, 0, 1)]),
                (sheet(2), vec![(100.0, 0, 0)]),
            ]
        );
        // Hover keeps working from the same plan.
        assert_eq!(board.hover().unwrap().tile_time(5.5), Some(4.0));

        // The first sheet's cells are cut from the decoded image.
        let image = image::RgbImage::from_fn(800, 450, |x, y| {
            image::Rgb(if (160..320).contains(&x) && y < 90 {
                RED
            } else {
                BLUE
            })
        });
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        let frames = board.split(&board.sheets[0], bytes.get_ref());
        let centre = |jpeg: &[u8]| {
            image::load_from_memory(jpeg)
                .unwrap()
                .to_rgb8()
                .get_pixel(80, 45)
                .0
        };
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].0, 0.0);
        assert!(close_to(centre(&frames[0].1), RED));
        assert_eq!(frames[1].0, 30.0);
        assert!(close_to(centre(&frames[1].1), BLUE));

        // No chapters, or a page of another video, leave the hover-only plan.
        assert!(
            !parse()
                .with_chapters(page, &[], Some(120.0))
                .has_chapter_frames()
        );
        assert!(
            !parse()
                .with_chapters("https://youtu.be/1123456789a", &chapters, Some(120.0))
                .has_chapter_frames()
        );
        // An existing chapter plan is never replaced.
        assert_eq!(
            board
                .clone()
                .with_chapters(page, &chapters[..1], Some(120.0)),
            board
        );
    }

    #[test]
    fn resuming_omits_complete_sheets_and_already_visible_cells() {
        let board = resolve("https://i.ytimg.com/sb/0123456789a/storyboard3_L1").unwrap();
        let available = [0.0, 4.0, 2.0].map(|time| ChapterFrame {
            time,
            jpeg: "AA==".to_owned(),
        });
        let remaining = board.missing_frames(&available[..2]).unwrap();
        assert_eq!(remaining.sheets.len(), 1);
        assert_eq!(remaining.sheets[0].cells, [(2.0, 1, 0)]);
        assert!(board.missing_frames(&available).is_none());
    }

    #[test]
    fn a_hook_result_must_match_the_active_video_and_cannot_be_live() {
        let page = "https://youtu.be/0123456789a?t=17";
        let mut entry = serde_json::json!({
            "id":"0123456789a", "duration":4,
            "chapters":[{"start_time":0}, {"start_time":2}],
            "formats":[{"format_id":"sb0","protocol":"mhtml","width":16,"height":8,
                "rows":1,"columns":2,"fps":0.5,
                "fragments":[{"url":"https://i.ytimg.com/sb/0123456789a/L0/M0.jpg?sig=private"}]}]
        });
        let from_hook = |entry: &Value| Storyboard::from_mpv_hook(page, &entry.to_string());
        let board = from_hook(&entry).unwrap();
        assert_eq!(board.sheets[0].cells, [(0.0, 0, 0), (2.0, 1, 0)]);
        assert_eq!(from_hook(&Value::String(entry.to_string())), Some(board));
        assert!(
            Storyboard::from_mpv_hook("https://youtu.be/1123456789a", &entry.to_string()).is_none()
        );
        assert!(Storyboard::from_mpv_hook(page, "{").is_none());
        entry["id"] = "1123456789a".into();
        assert!(from_hook(&entry).is_none());
        entry["id"] = "0123456789a".into();
        entry["is_live"] = true.into();
        assert!(from_hook(&entry).is_none());
        entry["is_live"] = false.into();
        entry["live_status"] = "is_live".into();
        assert!(from_hook(&entry).is_none());
    }

    #[test]
    fn replay_sampling_skips_the_fade_and_keeps_original_row_times() {
        assert_eq!(
            replay_samples(&[0.0, 2.0], Some(4.0)),
            [(0.0, 1.0), (2.0, 2.0)]
        );
        assert_eq!(replay_samples(&[0.0], Some(0.5)), [(0.0, 0.25)]);
        assert_eq!(replay_samples(&[0.0, 30.0], None)[0], (0.0, 1.5));
        assert_eq!(replay_samples(&[0.0], None), [(0.0, 0.0)]);
        assert!(replay_samples(&[-1.0, f64::NAN], None).is_empty());
        assert_eq!(replay_samples(&[1.0; 200], None).len(), MAX_FRAMES);
    }

    #[test]
    fn ignores_foreign_sheets_and_unrelated_video_ids() {
        assert!(resolve("https://i.ytimg.com.fake.org/sb/0123456789a/L1").is_none());
        assert!(resolve("https://i.ytimg.com/sb/1123456789a/L1").is_none());
        assert!(resolve("https://i.ytimg.com@example.org/sb/0123456789a/L1").is_none());
    }

    #[test]
    fn tiny_positions_follow_the_opening_fade_rule_without_crossing_a_cut() {
        let tiny = f64::from_bits(1);
        for start in [-0.0, tiny] {
            assert_eq!(frame_index(start, None, 1.0), Some(0));
            assert_eq!(frame_index(start, Some(1.0), 1.0), Some(0));
            assert_eq!(frame_index(start, Some(2.0), 1.0), Some(1));
        }
        assert_eq!(frame_index(1.0, Some(2.0), tiny), Some(0));
        assert_eq!(frame_index(f64::MAX, Some(f64::MAX), 2.0), None);
    }

    #[test]
    fn out_of_range_positions_cannot_alias_the_last_cell() {
        let last = f64::from(u32::MAX);
        assert_eq!(frame_index(last, None, 1.0), Some(u32::MAX));
        assert_eq!(frame_index(last + 1.0, None, 1.0), None);
        assert_eq!(frame_index(last + 0.5, Some(last + 2.0), 1.0), None);
        assert_eq!(frame_index(f64::MAX, None, 2.0), None);
    }

    #[test]
    fn skips_an_opening_fade_only_when_the_next_cell_precedes_the_cut() {
        let mut entry = serde_json::json!({
            "url": "https://example.org/talk.mp4", "duration": 10,
            "chapters": [{"start_time": 0}, {"start_time": 3}],
            "formats": [{"format_id": "sb0", "protocol": "mhtml", "width": 160, "height": 90,
                "columns": 5, "rows": 1, "fps": 0.5,
                "fragments": [{"url": "https://i.ytimg.com/sb/0123456789a/L0/M0.jpg"}]}]
        });
        let cells = |entry: &Value| {
            let board = parse_yt_dlp_json(&entry.to_string(), "https://youtu.be/0123456789a")
                .unwrap()
                .storyboard
                .unwrap();
            board.sheets[0].cells.clone()
        };
        assert_eq!(cells(&entry), [(0.0, 1, 0), (3.0, 2, 0)]);
        entry["chapters"][1]["start_time"] = 2.into();
        assert_eq!(cells(&entry), [(0.0, 0, 0), (2.0, 1, 0)]);
        entry["chapters"].as_array_mut().unwrap().pop();
        entry["duration"] = 1.into();
        assert_eq!(cells(&entry), [(0.0, 0, 0)]);
    }

    #[test]
    fn malformed_storyboards_do_not_affect_the_stream_or_chapters() {
        use serde_json::json;
        let format = json!({
            "format_id": "sb2", "protocol": "mhtml", "width": 160, "height": 90,
            "columns": 5, "rows": 5, "fps": 0.2,
            "fragments": [{"url": "https://i.ytimg.com/sb/0123456789a/L2/M0.jpg?sigh=secret"}]
        });
        for (field, value) in [
            ("width", json!(u64::MAX)),
            ("height", json!(0)),
            ("columns", json!(0)),
            ("rows", json!(-1)),
            ("fps", json!(0)),
            ("fps", json!("nan")),
            ("fragments", json!([null, {}, {"url": 0}])),
            ("fragments", json!([])),
            ("protocol", json!("https")),
        ] {
            let mut invalid = format.clone();
            invalid[field] = value;
            let mut entry = json!({
                "url": "https://example.org/talk.mp4",
                "chapters": [{"start_time": 0, "title": "Introduction"}],
                "formats": [invalid]
            });
            let parse = |entry: &Value| {
                parse_yt_dlp_json(&entry.to_string(), "https://youtu.be/0123456789a").unwrap()
            };
            let stream = parse(&entry);
            assert_eq!(stream.media_url, "https://example.org/talk.mp4");
            assert_eq!(stream.chapters[0].title.as_deref(), Some("Introduction"));
            assert!(stream.storyboard.is_none(), "{field}");
            entry["formats"]
                .as_array_mut()
                .unwrap()
                .push(format.clone());
            let valid = parse(&entry).storyboard.unwrap();
            assert!(!format!("{valid:?}").contains("secret"));
        }
    }
}
