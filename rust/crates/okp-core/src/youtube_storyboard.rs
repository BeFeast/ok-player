//! YouTube's yt-dlp "sb" formats are contact sheets. Pick a single rendition,
//! group chapters by sheet, then download each needed image just once. Signed
//! image addresses stay in the resolver. Only individual JPEGs cross the ABI.
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    url_poster,
    url_resolver::{MAX_STDOUT_BYTES, ResolvedChapter, extract_chapters},
    youtube_access::youtube_video_id,
};

// Keep URLs and cell coordinates for later scrolls, without eagerly downloading
// extra images. The metadata budget is separate from a single fetch/cache.
const MAX_PLANNED_CHAPTERS: usize = 1024;
const MAX_SHEETS: usize = 12;
/// Limit both decoded samples and the corresponding in-memory preview slots.
pub const MAX_FRAMES: usize = 128;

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
    pub fragment_url: Box<dyn Fn(usize) -> Option<Cow<'a, str>> + 'a>,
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
                        fragments
                            .get(idx)
                            .and_then(|f| f["url"].as_str())
                            .map(Cow::Borrowed)
                    }),
                })
            }),
        )
    }

    /// Parse YouTube's Innertube `storyboards.playerStoryboardSpecRenderer.spec`
    /// string from a `/youtubei/v1/player` reply into a validated [`Storyboard`].
    /// Live replies and malformed or foreign-host specs return `None` without
    /// affecting playback or chapters.
    pub fn from_player_reply(
        page: &str,
        reply: &Value,
        duration: Option<f64>,
        chapters: &[ResolvedChapter],
    ) -> Option<Self> {
        if chapters.is_empty()
            || reply
                .pointer("/videoDetails/isLiveContent")
                .and_then(Value::as_bool)
                == Some(true)
        {
            return None;
        }
        let spec = reply
            .pointer("/storyboards/playerStoryboardSpecRenderer/spec")
            .and_then(Value::as_str)?;
        let mut parts = spec.split('|');
        let raw_base = parts.next()?.trim();
        if raw_base.is_empty() {
            return None;
        }
        let base_url: Cow<'_, str> = if raw_base.starts_with("//") {
            Cow::Owned(format!("https:{raw_base}"))
        } else if raw_base.starts_with('/') {
            Cow::Owned(format!("https://i.ytimg.com{raw_base}"))
        } else {
            Cow::Borrowed(raw_base)
        };
        let valid_duration = duration.filter(|d| d.is_finite() && *d > 0.0);
        let formats = parts.enumerate().filter_map(|(level_idx, raw_level)| {
            let mut fields = raw_level.split('#');
            let width = fields.next()?.parse::<u64>().ok().filter(|&v| v > 0)?;
            let height = fields.next()?.parse::<u64>().ok().filter(|&v| v > 0)?;
            let frame_count = fields.next()?.parse::<u64>().ok().filter(|&v| v > 0)?;
            let columns = fields.next()?.parse::<u64>().ok().filter(|&v| v > 0)?;
            let rows = fields.next()?.parse::<u64>().ok().filter(|&v| v > 0)?;
            let interval_ms = fields.next()?.parse::<u64>().ok()?;
            let name = fields.next()?;
            let sigh = fields.next()?;
            if fields.next().is_some() || name.is_empty() {
                return None;
            }
            let fps = if let Some(dur) = valid_duration {
                frame_count as f64 / dur
            } else if interval_ms > 0 {
                1000.0 / interval_ms as f64
            } else {
                return None;
            };
            let per_sheet = columns.checked_mul(rows)?;
            let fragments_len = usize::try_from(frame_count.div_ceil(per_sheet)).ok()?;
            let mut template = base_url
                .replace("$L", &level_idx.to_string())
                .replace("$N", name);
            if !sigh.is_empty() {
                let sep = if template.contains('?') { '&' } else { '?' };
                template.push(sep);
                template.push_str("sigh=");
                template.push_str(sigh);
            }
            Some(StoryboardFormat {
                format_id: Some("sb"),
                protocol: Some("mhtml"),
                width: Some(width),
                height: Some(height),
                columns: Some(columns),
                rows: Some(rows),
                fps: Some(fps),
                fragments_len,
                fragment_url: Box::new(move |idx| {
                    Some(Cow::Owned(template.replace("$M", &idx.to_string())))
                }),
            })
        });
        Self::parse_iter(page, valid_duration, chapters, formats)
    }

    pub(crate) fn parse_iter<'a>(
        page: &str,
        duration: Option<f64>,
        chapters: &[ResolvedChapter],
        formats: impl Iterator<Item = StoryboardFormat<'a>>,
    ) -> Option<Self> {
        if chapters.is_empty() {
            return None;
        }
        let id = youtube_video_id(page)?;
        let prefix = format!("https://i.ytimg.com/sb/{id}/");
        formats
            .filter_map(|format| Self::rendition(&format, &prefix, chapters, duration))
            // Prefer 160 px (2x at 80 pt) over a large set of high-resolution sheets.
            .min_by_key(|s| (s.width.abs_diff(160), s.sheets.len()))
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
        for (index, chapter) in chapters.iter().take(MAX_PLANNED_CHAPTERS).enumerate() {
            let end = chapters.get(index + 1).map(|next| next.start).or(duration);
            let Some(frame) = frame_index(chapter.start, end, fps) else {
                continue;
            };
            let sheet = frame / (columns * rows);
            let idx = sheet as usize;
            let url = if idx < format.fragments_len {
                (format.fragment_url)(idx)
            } else {
                None
            };
            let Some(url) = url else {
                continue;
            };
            let url_ref = url.as_ref();
            if !url_ref.starts_with(prefix)
                || url_ref.len() > 4096
                || url_ref.chars().any(char::is_whitespace)
            {
                continue;
            }
            let page = groups.entry(sheet).or_insert_with(|| Sheet {
                url: url.into_owned(),
                cells: Vec::new(),
            });
            page.cells
                .push((chapter.start, frame % columns, (frame / columns) % rows));
        }
        (!groups.is_empty()).then(|| Self {
            width,
            height,
            sheets: groups.into_values().collect(),
        })
    }

    /// Select a bounded, memory-only request for rows intersecting the current
    /// viewport. Keep nearby cells on the same sheet to avoid downloading the
    /// same image again after a small scroll. Never expose signed sheet URLs.
    pub fn visible_chapters(
        &self,
        first: f64,
        last: f64,
        cached: impl Fn(f64) -> bool,
    ) -> Option<Self> {
        let mut sheets = Vec::new();
        let mut remaining = MAX_FRAMES;
        for sheet in &self.sheets {
            let Some(start) = sheet
                .cells
                .iter()
                .position(|&(t, _, _)| first <= t && t <= last && !cached(t))
            else {
                continue;
            };
            let cells: Vec<_> = sheet.cells[start..]
                .iter()
                .filter(|&&(time, _, _)| !cached(time))
                .take(remaining)
                .copied()
                .collect();
            remaining -= cells.len();
            sheets.push(Sheet {
                url: sheet.url.clone(),
                cells,
            });
            if remaining == 0 || sheets.len() == MAX_SHEETS {
                break;
            }
        }
        (!sheets.is_empty()).then_some(Self {
            width: self.width,
            height: self.height,
            sheets,
        })
    }

    /// Resume after losing a local replay. Frames retain their original
    /// chapter times, so a complete sheet needs no second request.
    pub fn missing_frames(&self, available: &[ChapterFrame]) -> Option<Self> {
        let mut pending = self.visible_chapters(0.0, f64::INFINITY, |_| false)?;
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
        // Non-scrolling callers retain the original single-request limits.
        let Some(request) = self.visible_chapters(0.0, f64::INFINITY, |_| false) else {
            return;
        };
        for sheet in &request.sheets {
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

    #[test]
    fn scroll_to_chapters_beyond_the_first_sheet_and_frame_budgets() {
        // Ten chapters per sheet. Chapter 149 is beyond both startup budgets.
        let entry = serde_json::json!({
            "id": "0123456789a",
            "duration": 150,
            "chapters": (0..150).map(|t| serde_json::json!({"start_time":t})).collect::<Vec<_>>(),
            "formats": [{
                "format_id":"sb1","protocol":"mhtml","width":16,"height":8,
                "rows":1,"columns":10,"fps":1.0,
                "fragments":(0..15).map(|i| serde_json::json!({
                    "url": format!("https://i.ytimg.com/sb/0123456789a/M{i}.jpg")
                })).collect::<Vec<_>>()
            }]
        });
        let board =
            Storyboard::from_mpv_hook("https://youtu.be/0123456789a", &entry.to_string()).unwrap();
        let late = board
            .sheets
            .iter()
            .find(|sheet| sheet.cells.iter().any(|cell| cell.0 == 149.0))
            .expect("scrolling to the last chapter must still have a valid sheet");
        let initial = board.missing_frames(&[]).unwrap();
        assert_eq!(initial.sheets.len(), MAX_SHEETS);
        assert!(
            initial
                .sheets
                .iter()
                .all(|s| s.cells.iter().all(|c| c.0 < 120.0))
        );
        let visible = board
            .visible_chapters(146.0, 149.0, |t| t == 147.0)
            .unwrap();
        assert_eq!(visible.sheets.len(), 1);
        assert_eq!(visible.sheets[0].url, late.url);
        assert_eq!(
            visible.sheets[0].cells,
            [(146.0, 6, 0), (148.0, 8, 0), (149.0, 9, 0)]
        );
        assert!(board.visible_chapters(146.0, 149.0, |_| true).is_none());
        let image = image::RgbImage::from_pixel(160, 8, image::Rgb([80, 120, 40]));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        let cropped = visible.split(&visible.sheets[0], bytes.get_ref());
        assert!(
            cropped
                .iter()
                .any(|(time, jpeg)| *time == 149.0 && !jpeg.is_empty())
        );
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

    #[test]
    fn from_player_reply_parses_spec_selects_160px_rendition_and_maps_chapters() {
        let page = "https://www.youtube.com/watch?v=0123456789a";
        let chapters = vec![
            ResolvedChapter {
                start: 0.0,
                title: Some("Intro".to_owned()),
            },
            ResolvedChapter {
                start: 50.0,
                title: Some("Middle".to_owned()),
            },
            ResolvedChapter {
                start: 130.0,
                title: Some("Later".to_owned()),
            },
        ];
        // duration = 300s, frame_count = 60 => fps = 0.2 (1 frame every 5s)
        // L2: 160x90, 5x5 = 25 frames/sheet => frames 0..24 on M0, 25..49 on M1
        // 0s -> frame 1 (col 1, row 0) on M0
        // 50s -> frame 10 (col 0, row 2) on M0
        // 130s -> frame 26 (col 1, row 0) on M1
        let reply = serde_json::json!({
            "videoDetails": { "videoId": "0123456789a", "lengthSeconds": "300" },
            "storyboards": {
                "playerStoryboardSpecRenderer": {
                    "spec": "https://i.ytimg.com/sb/0123456789a/storyboard3_L$L/$N.jpg?sqp=abc|48#27#100#10#10#0#default#sig0|80#45#60#10#10#5000#M$M#sig1|160#90#60#5#5#5000#M$M#sig2"
                }
            }
        });
        let board = Storyboard::from_player_reply(page, &reply, Some(300.0), &chapters).unwrap();
        assert_eq!((board.width, board.height), (160, 90));
        assert_eq!(board.sheets.len(), 2);
        assert_eq!(
            board.sheets[0].url,
            "https://i.ytimg.com/sb/0123456789a/storyboard3_L2/M0.jpg?sqp=abc&sigh=sig2"
        );
        assert_eq!(board.sheets[0].cells, [(0.0, 1, 0), (50.0, 0, 2)]);
        assert_eq!(
            board.sheets[1].url,
            "https://i.ytimg.com/sb/0123456789a/storyboard3_L2/M1.jpg?sqp=abc&sigh=sig2"
        );
        assert_eq!(board.sheets[1].cells, [(130.0, 1, 0)]);

        // Path-relative base URL is also accepted when normalized to i.ytimg.com.
        let rel_reply = serde_json::json!({
            "storyboards": {
                "playerStoryboardSpecRenderer": {
                    "spec": "/sb/0123456789a/storyboard3_L$L/$N.jpg|160#90#60#5#5#5000#M$M#sig2"
                }
            }
        });
        let rel_board =
            Storyboard::from_player_reply(page, &rel_reply, Some(300.0), &chapters).unwrap();
        assert_eq!(
            rel_board.sheets[0].url,
            "https://i.ytimg.com/sb/0123456789a/storyboard3_L0/M0.jpg?sigh=sig2"
        );
    }

    #[test]
    fn from_player_reply_rejects_live_foreign_and_malformed_specs() {
        let page = "https://www.youtube.com/watch?v=0123456789a";
        let chapters = vec![ResolvedChapter {
            start: 0.0,
            title: Some("Intro".to_owned()),
        }];
        let valid_spec = "https://i.ytimg.com/sb/0123456789a/storyboard3_L$L/$N.jpg?sqp=abc|160#90#60#5#5#5000#M$M#sig2";

        // Live video must be rejected.
        let live = serde_json::json!({
            "videoDetails": { "isLiveContent": true },
            "storyboards": { "playerStoryboardSpecRenderer": { "spec": valid_spec } }
        });
        assert!(Storyboard::from_player_reply(page, &live, Some(300.0), &chapters).is_none());

        // Foreign host or wrong video id must be rejected.
        for bad_spec in [
            "https://evil.example/sb/0123456789a/storyboard3_L$L/$N.jpg|160#90#60#5#5#5000#M$M#sig",
            "https://i.ytimg.com/sb/othervideo1/storyboard3_L$L/$N.jpg|160#90#60#5#5#5000#M$M#sig",
            "https://i.ytimg.com/sb/0123456789a/storyboard3_L$L/$N.jpg|malformed#only#three",
            "",
        ] {
            let reply = serde_json::json!({
                "storyboards": { "playerStoryboardSpecRenderer": { "spec": bad_spec } }
            });
            assert!(
                Storyboard::from_player_reply(page, &reply, Some(300.0), &chapters).is_none(),
                "expected None for {bad_spec}"
            );
        }

        // Empty chapters or missing spec degrade cleanly to None.
        let ok_reply = serde_json::json!({
            "storyboards": { "playerStoryboardSpecRenderer": { "spec": valid_spec } }
        });
        assert!(Storyboard::from_player_reply(page, &ok_reply, Some(300.0), &[]).is_none());
        assert!(
            Storyboard::from_player_reply(page, &serde_json::json!({}), Some(300.0), &chapters)
                .is_none()
        );
    }
}
