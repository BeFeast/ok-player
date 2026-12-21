//! Whole-timeline plan over YouTube's storyboard contact sheets, for the seek
//! hover preview at any pointer time (the chapter plan in
//! [`crate::youtube_storyboard`] only keeps the cells for chapter starts).
//!
//! One rendition is chosen once per video. Each sheet is a grid of
//! `columns × rows` cells sampled at a fixed rate, so a time maps to a sheet
//! and a cell without any further request. Signed sheet addresses never leave
//! this type: `Debug` only reports counts, and only cropped JPEG cells reach a
//! shell. Nothing here touches the disk.

use std::fmt;

use serde_json::Value;

use crate::{url_poster, youtube_access::youtube_video_id};

/// Upper bound on sheets kept for one video (a 12 h stream at the 160 px level
/// stays well under this); larger plans are rejected rather than truncated.
pub const MAX_TIMELINE_SHEETS: usize = 1024;
const MAX_URL_LEN: usize = 4096;
const MICROS: f64 = 1_000_000.0;

/// Which storyboard cell covers a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TimelineCell {
    pub sheet: usize,
    pub column: u32,
    pub row: u32,
}

/// A validated, bounded, in-memory storyboard plan for the whole video.
#[derive(Clone, PartialEq, Eq)]
pub struct StoryboardTimeline {
    width: u32,
    height: u32,
    columns: u32,
    rows: u32,
    /// Sampling rate in frames per million seconds, so the plan stays `Eq`.
    micro_fps: u64,
    /// Number of sampled frames when the source reports it.
    frame_count: Option<u64>,
    sheets: Vec<String>,
}

impl fmt::Debug for StoryboardTimeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoryboardTimeline")
            .field("cell", &(self.width, self.height))
            .field("grid", &(self.columns, self.rows))
            .field("sheets", &self.sheets.len())
            .finish()
    }
}

/// One candidate storyboard rendition, already detached from its source JSON.
pub struct TimelineFormat {
    pub format_id: Option<String>,
    pub protocol: Option<String>,
    pub width: Option<u64>,
    pub height: Option<u64>,
    pub columns: Option<u64>,
    pub rows: Option<u64>,
    pub fps: Option<f64>,
    pub frame_count: Option<u64>,
    pub sheet_urls: Vec<String>,
}

impl StoryboardTimeline {
    /// Pick the rendition closest to 160 px wide among validated candidates.
    /// Every sheet address must point at this video's `i.ytimg.com/sb/` folder.
    pub fn from_formats(
        page: &str,
        formats: impl IntoIterator<Item = TimelineFormat>,
    ) -> Option<Self> {
        let id = youtube_video_id(page)?;
        let prefix = format!("https://i.ytimg.com/sb/{id}/");
        formats
            .into_iter()
            .filter_map(|format| Self::rendition(format, &prefix))
            .min_by_key(|plan| (plan.width.abs_diff(160), plan.sheets.len()))
    }

    /// Read the yt-dlp `formats` list (`sb*` / `mhtml` entries with fragments).
    pub fn from_yt_dlp_entry(page: &str, entry: &Value) -> Option<Self> {
        let formats = entry.get("formats")?.as_array()?;
        Self::from_formats(
            page,
            formats.iter().filter_map(|format| {
                let fragments = format.get("fragments")?.as_array()?;
                Some(TimelineFormat {
                    format_id: format
                        .get("format_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    protocol: format
                        .get("protocol")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    width: format.get("width").and_then(Value::as_u64),
                    height: format.get("height").and_then(Value::as_u64),
                    columns: format.get("columns").and_then(Value::as_u64),
                    rows: format.get("rows").and_then(Value::as_u64),
                    fps: format.get("fps").and_then(Value::as_f64),
                    frame_count: None,
                    sheet_urls: fragments
                        .iter()
                        .map(|fragment| fragment["url"].as_str().unwrap_or_default().to_owned())
                        .collect(),
                })
            }),
        )
    }

    /// Parse Innertube's `storyboards.playerStoryboardSpecRenderer.spec` from a
    /// `/youtubei/v1/player` reply, the route the direct players take without
    /// yt-dlp. Live replies and malformed or foreign specs return `None`.
    pub fn from_player_reply(page: &str, reply: &Value, duration: Option<f64>) -> Option<Self> {
        if reply
            .pointer("/videoDetails/isLiveContent")
            .and_then(Value::as_bool)
            == Some(true)
        {
            return None;
        }
        let spec = reply
            .pointer("/storyboards/playerStoryboardSpecRenderer/spec")
            .and_then(Value::as_str)?;
        let duration = duration.filter(|value| value.is_finite() && *value > 0.0);
        let mut parts = spec.split('|');
        let raw_base = parts.next()?.trim();
        if raw_base.is_empty() {
            return None;
        }
        let base = if raw_base.starts_with("//") {
            format!("https:{raw_base}")
        } else if raw_base.starts_with('/') {
            format!("https://i.ytimg.com{raw_base}")
        } else {
            raw_base.to_owned()
        };
        let formats = parts.enumerate().filter_map(|(level, raw)| {
            let fields: Vec<&str> = raw.split('#').collect();
            let [
                width,
                height,
                frames,
                columns,
                rows,
                interval_ms,
                name,
                sigh,
            ] = fields[..]
            else {
                return None;
            };
            let number = |raw: &str| raw.parse::<u64>().ok().filter(|value| *value > 0);
            let (width, height) = (number(width)?, number(height)?);
            let (frames, columns, rows) = (number(frames)?, number(columns)?, number(rows)?);
            if name.is_empty() {
                return None;
            }
            let fps = match (duration, raw_interval(interval_ms)) {
                (Some(duration), _) => frames as f64 / duration,
                (None, Some(interval)) => 1000.0 / interval as f64,
                (None, None) => return None,
            };
            let per_sheet = columns.checked_mul(rows)?;
            let sheet_count = usize::try_from(frames.div_ceil(per_sheet)).ok()?;
            if sheet_count > MAX_TIMELINE_SHEETS {
                return None;
            }
            let mut template = base.replace("$L", &level.to_string()).replace("$N", name);
            if !sigh.is_empty() {
                template.push(if template.contains('?') { '&' } else { '?' });
                template.push_str("sigh=");
                template.push_str(sigh);
            }
            Some(TimelineFormat {
                format_id: Some(format!("sb{level}")),
                protocol: Some("mhtml".to_owned()),
                width: Some(width),
                height: Some(height),
                columns: Some(columns),
                rows: Some(rows),
                fps: Some(fps),
                frame_count: Some(frames),
                sheet_urls: (0..sheet_count)
                    .map(|sheet| template.replace("$M", &sheet.to_string()))
                    .collect(),
            })
        });
        Self::from_formats(page, formats)
    }

    fn rendition(format: TimelineFormat, prefix: &str) -> Option<Self> {
        if !format.format_id.as_deref()?.starts_with("sb") || format.protocol.as_deref()? != "mhtml"
        {
            return None;
        }
        let dimension = |raw: Option<u64>, max: u32| {
            let value = u32::try_from(raw?).ok()?;
            (1..=max).contains(&value).then_some(value)
        };
        let width = dimension(format.width, 320)?;
        let height = dimension(format.height, 180)?;
        let columns = dimension(format.columns, 32)?;
        let rows = dimension(format.rows, 32)?;
        let fps = format.fps.filter(|fps| fps.is_finite() && *fps > 0.0)?;
        let micro_fps = (fps * MICROS).round();
        if !(1.0..=1e12).contains(&micro_fps) {
            return None;
        }
        let sheets = format.sheet_urls;
        if sheets.is_empty()
            || sheets.len() > MAX_TIMELINE_SHEETS
            || sheets.iter().any(|url| {
                !url.starts_with(prefix)
                    || url.len() > MAX_URL_LEN
                    || url.chars().any(char::is_whitespace)
            })
        {
            return None;
        }
        Some(Self {
            width,
            height,
            columns,
            rows,
            micro_fps: micro_fps as u64,
            frame_count: format.frame_count,
            sheets,
        })
    }

    /// Cell size in pixels.
    #[must_use]
    pub fn cell_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Number of contact sheets in the plan.
    #[must_use]
    pub fn sheet_count(&self) -> usize {
        self.sheets.len()
    }

    /// The cell sampled at or just before `time` seconds; times past the last
    /// sample stay on the last cell, negative or non-finite times have none.
    #[must_use]
    pub fn cell_at(&self, time: f64) -> Option<TimelineCell> {
        let frame = self.frame_at(time)?;
        let per_sheet = u64::from(self.columns) * u64::from(self.rows);
        Some(TimelineCell {
            sheet: usize::try_from(frame / per_sheet).ok()?,
            column: (frame % u64::from(self.columns)) as u32,
            row: ((frame / u64::from(self.columns)) % u64::from(self.rows)) as u32,
        })
    }

    /// When the cell covering `time` starts, so every time inside one cell
    /// shares one preview cache key (#1357). [`Self::cell_at`] maps the
    /// returned time back to the same cell.
    #[must_use]
    pub fn cell_start(&self, time: f64) -> Option<f64> {
        let frame = self.frame_at(time)?;
        Some(frame as f64 * MICROS / self.micro_fps as f64)
    }

    fn frame_at(&self, time: f64) -> Option<u64> {
        if !time.is_finite() || time < 0.0 {
            return None;
        }
        let per_sheet = u64::from(self.columns) * u64::from(self.rows);
        let capacity = per_sheet * self.sheets.len() as u64;
        let last = self
            .frame_count
            .unwrap_or(capacity)
            .min(capacity)
            .checked_sub(1)?;
        // The epsilon keeps a cell start from `cell_start` on its own cell
        // despite the rounding of the division there.
        let frame = ((time * self.micro_fps as f64) / MICROS + 1e-6).floor();
        Some(if frame >= last as f64 {
            last
        } else {
            frame as u64
        })
    }

    /// Download and decode one contact sheet. Call off the UI thread.
    pub fn fetch_sheet(&self, sheet: usize) -> Option<image::DynamicImage> {
        let url = self.sheets.get(sheet)?;
        let bytes = url_poster::fetch_image(url, 0).ok()?;
        url_poster::decode_image(&bytes).ok()
    }

    /// Crop `cell` out of a decoded sheet and encode it as a JPEG.
    #[must_use]
    pub fn cell_jpeg(&self, sheet: &image::DynamicImage, cell: TimelineCell) -> Option<Vec<u8>> {
        let image = self.cell_image(sheet, cell)?.to_rgb8();
        let mut data = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 85)
            .encode_image(&image)
            .ok()?;
        Some(data)
    }

    /// Crop `cell` out of a decoded sheet, or `None` when the sheet is smaller
    /// than the plan says.
    #[must_use]
    pub fn cell_image(
        &self,
        sheet: &image::DynamicImage,
        cell: TimelineCell,
    ) -> Option<image::DynamicImage> {
        let (w, h) = (self.width, self.height);
        let right = cell.column.checked_add(1)?.checked_mul(w)?;
        let bottom = cell.row.checked_add(1)?.checked_mul(h)?;
        if right > sheet.width() || bottom > sheet.height() {
            return None;
        }
        Some(sheet.crop_imm(cell.column * w, cell.row * h, w, h))
    }
}

fn raw_interval(raw: &str) -> Option<u64> {
    raw.parse::<u64>().ok().filter(|value| *value > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PAGE: &str = "https://www.youtube.com/watch?v=0123456789a";
    const SPEC: &str = "https://i.ytimg.com/sb/0123456789a/storyboard3_L$L/$N.jpg?sqp=abc|48#27#100#10#10#0#default#sig0|80#45#60#10#10#5000#M$M#sig1|160#90#60#5#5#5000#M$M#sig2";

    fn reply(spec: &str) -> Value {
        json!({
            "videoDetails": { "videoId": "0123456789a", "lengthSeconds": "300" },
            "storyboards": { "playerStoryboardSpecRenderer": { "spec": spec } }
        })
    }

    #[test]
    fn player_spec_maps_any_time_to_a_sheet_and_cell_without_chapters() {
        // 60 frames over 300 s = one frame every 5 s; 5×5 cells per sheet.
        let plan = StoryboardTimeline::from_player_reply(PAGE, &reply(SPEC), Some(300.0)).unwrap();
        assert_eq!(plan.cell_size(), (160, 90));
        assert_eq!(plan.sheet_count(), 3);
        assert_eq!(
            plan.sheets[1],
            "https://i.ytimg.com/sb/0123456789a/storyboard3_L2/M1.jpg?sqp=abc&sigh=sig2"
        );
        let cell = |sheet, column, row| Some(TimelineCell { sheet, column, row });
        assert_eq!(plan.cell_at(0.0), cell(0, 0, 0));
        assert_eq!(plan.cell_at(4.9), cell(0, 0, 0));
        assert_eq!(plan.cell_at(5.0), cell(0, 1, 0));
        assert_eq!(plan.cell_at(57.0), cell(0, 1, 2));
        // 1657 s (27:37) on a 300 s plan clamps to the last frame (59 → sheet 2, cell 9).
        assert_eq!(plan.cell_at(1657.0), cell(2, 4, 1));
        assert_eq!(plan.cell_at(130.0), cell(1, 1, 0));
        assert_eq!(plan.cell_at(-1.0), None);
        assert_eq!(plan.cell_at(f64::NAN), None);
        assert!(
            !format!("{plan:?}").contains("sig2"),
            "Debug must not leak signed URLs"
        );
    }

    #[test]
    fn yt_dlp_formats_build_the_same_plan() {
        let entry = json!({
            "formats": [
                {"format_id":"sb0","protocol":"mhtml","width":320,"height":180,"rows":3,"columns":3,"fps":0.2,
                 "fragments":[{"url":"https://i.ytimg.com/sb/0123456789a/storyboard3_L3/M0.jpg?sigh=a"}]},
                {"format_id":"sb1","protocol":"mhtml","width":160,"height":90,"rows":5,"columns":5,"fps":0.2,
                 "fragments":[{"url":"https://i.ytimg.com/sb/0123456789a/storyboard3_L2/M0.jpg?sigh=b"},
                              {"url":"https://i.ytimg.com/sb/0123456789a/storyboard3_L2/M1.jpg?sigh=b"}]},
                {"format_id":"137","protocol":"https","width":1920,"height":1080}
            ]
        });
        let plan = StoryboardTimeline::from_yt_dlp_entry(PAGE, &entry).unwrap();
        assert_eq!(plan.cell_size(), (160, 90));
        assert_eq!(plan.sheet_count(), 2);
        assert_eq!(
            plan.cell_at(130.0),
            Some(TimelineCell {
                sheet: 1,
                column: 1,
                row: 0
            })
        );
        // Without a reported frame count, the last cell of the last sheet bounds the plan.
        assert_eq!(
            plan.cell_at(10_000.0),
            Some(TimelineCell {
                sheet: 1,
                column: 4,
                row: 4
            })
        );
    }

    #[test]
    fn live_foreign_and_malformed_storyboards_yield_no_plan() {
        let live = json!({
            "videoDetails": { "isLiveContent": true },
            "storyboards": { "playerStoryboardSpecRenderer": { "spec": SPEC } }
        });
        assert!(StoryboardTimeline::from_player_reply(PAGE, &live, Some(300.0)).is_none());
        for spec in [
            "https://evil.example/sb/0123456789a/storyboard3_L$L/$N.jpg|160#90#60#5#5#5000#M$M#sig",
            "https://i.ytimg.com/sb/othervideo1/storyboard3_L$L/$N.jpg|160#90#60#5#5#5000#M$M#sig",
            "https://i.ytimg.com/sb/0123456789a/storyboard3_L$L/$N.jpg|malformed#only#three",
            "https://i.ytimg.com/sb/0123456789a/storyboard3_L$L/$N.jpg|160#90#0#5#5#5000#M$M#sig",
            "",
        ] {
            assert!(
                StoryboardTimeline::from_player_reply(PAGE, &reply(spec), Some(300.0)).is_none(),
                "expected no plan for {spec:?}"
            );
        }
        assert!(StoryboardTimeline::from_player_reply(PAGE, &json!({}), Some(300.0)).is_none());
        // A non-YouTube page never gets a plan, even with a valid spec.
        assert!(
            StoryboardTimeline::from_player_reply(
                "https://example.org/v",
                &reply(SPEC),
                Some(300.0)
            )
            .is_none()
        );
        // One bad fragment rejects that rendition instead of shifting sheet indices.
        let entry = json!({"formats":[{"format_id":"sb1","protocol":"mhtml","width":160,"height":90,
            "rows":5,"columns":5,"fps":0.2,"fragments":[
                {"url":"https://i.ytimg.com/sb/0123456789a/M0.jpg"},{"url":"https://evil.example/M1.jpg"}]}]});
        assert!(StoryboardTimeline::from_yt_dlp_entry(PAGE, &entry).is_none());
    }

    #[test]
    fn cell_jpeg_crops_the_requested_cell_and_rejects_out_of_bounds() {
        let plan = StoryboardTimeline::from_player_reply(PAGE, &reply(SPEC), Some(300.0)).unwrap();
        // A 2×1 sheet of 160×90 cells: red then green.
        let sheet = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(320, 90, |x, _| {
            if x < 160 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 255, 0])
            }
        }));
        let second = plan
            .cell_jpeg(
                &sheet,
                TimelineCell {
                    sheet: 0,
                    column: 1,
                    row: 0,
                },
            )
            .unwrap();
        let decoded = image::load_from_memory(&second).unwrap().to_rgb8();
        assert_eq!(decoded.dimensions(), (160, 90));
        let pixel = decoded.get_pixel(80, 45);
        assert!(
            pixel[1] > 200 && pixel[0] < 60,
            "expected the green cell, got {pixel:?}"
        );
        assert!(
            plan.cell_jpeg(
                &sheet,
                TimelineCell {
                    sheet: 0,
                    column: 2,
                    row: 0
                }
            )
            .is_none()
        );
        assert!(
            plan.cell_jpeg(
                &sheet,
                TimelineCell {
                    sheet: 0,
                    column: 0,
                    row: 1
                }
            )
            .is_none()
        );
    }

    /// #1357: a hover snaps to the start of its cell, and that start maps back
    /// to the same cell even when the sampling rate is not a whole number.
    #[test]
    fn cell_start_is_the_first_time_of_its_cell_and_round_trips() {
        let plan = StoryboardTimeline::from_player_reply(PAGE, &reply(SPEC), Some(300.0)).unwrap();
        // One frame every 5 s.
        assert_eq!(plan.cell_start(0.0), Some(0.0));
        assert_eq!(plan.cell_start(12.4), Some(10.0));
        assert_eq!(plan.cell_start(14.999), Some(10.0));
        assert_eq!(plan.cell_start(15.0), Some(15.0));
        // Past the end the last cell (frame 59) starts at 295 s.
        assert_eq!(plan.cell_start(10_000.0), Some(295.0));
        assert_eq!(plan.cell_start(-1.0), None);
        assert_eq!(plan.cell_start(f64::NAN), None);

        // 61 frames over 183 s: one every 3 s (a rate of 1/3 fps).
        let odd = StoryboardTimeline::from_player_reply(
            PAGE,
            &reply("https://i.ytimg.com/sb/0123456789a/storyboard3_L$L/$N.jpg?sqp=abc|160#90#61#5#5#3000#M$M#sig"),
            Some(183.0),
        )
        .unwrap();
        for frame in 0..61u32 {
            let time = f64::from(frame) * 3.0 + 1.7;
            let start = odd.cell_start(time).unwrap();
            assert!(
                (start - f64::from(frame) * 3.0).abs() < 0.01,
                "{frame}: {start}"
            );
            assert_eq!(odd.cell_at(start), odd.cell_at(time), "frame {frame}");
        }
    }
}
