//! Keep the originals editable in the draft and send one bounded contact sheet.
use super::*;
use image::{DynamicImage, ImageFormat, ImageReader, Rgba, RgbaImage};
use std::io::Cursor;

pub const MAX_SCREENSHOTS: usize = 4;
const INVALID: &str = "Cannot read this PNG. Choose a screenshot up to 4096 × 4096 pixels.";
const LIMIT: &str = "Remove a screenshot before adding another. Up to four are allowed.";

fn decode(bytes: &[u8]) -> Result<DynamicImage, &'static str> {
    validate_png(bytes)?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(80 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().map_err(|_| INVALID)
}

fn encode(pixels: RgbaImage) -> Result<Vec<u8>, &'static str> {
    let mut png = Cursor::new(Vec::new());
    pixels
        .write_to(&mut png, ImageFormat::Png)
        .map_err(|_| INVALID)?;
    validate_png(png.get_ref())?;
    Ok(png.into_inner())
}

/// Local files may contain private text chunks or additional animation frames.
/// Keep just the visible bitmap. No file name or path goes into the report.
pub fn import_screenshot(path: &Path) -> Result<String, &'static str> {
    let mut bytes = Vec::new();
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(INVALID);
    }
    File::open(path)
        .map_err(|_| INVALID)?
        .take(MAX_SCREENSHOT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| INVALID)?;
    let mut image = decode(&bytes)?.into_rgba8();
    // Hidden RGB channels must not survive publication or bleed into the thumbnail.
    for pixel in image.pixels_mut() {
        if pixel[3] == 0 {
            *pixel = Rgba([0, 0, 0, 0]);
        }
    }
    let pixels = if u64::from(image.width()) * u64::from(image.height()) > 1_500_000 {
        DynamicImage::ImageRgba8(image)
            .thumbnail(1500, 1000)
            .into_rgba8()
    } else {
        image
    };
    Report::encode_screenshot(&encode(pixels)?)
}

/// Decode only one source at a time, and never hand the full bitmap to a thumbnail widget.
pub fn preview(encoded: &str) -> Result<Vec<u8>, &'static str> {
    encode(
        decode(&decode_png(encoded)?)?
            .thumbnail(192, 128)
            .into_rgba8(),
    )
}

impl Report {
    pub fn screenshots(&self) -> impl Iterator<Item = &String> {
        self.screenshot.iter().chain(&self.extra_screenshots)
    }

    pub fn screenshot_bytes(&self) -> Result<Option<Vec<u8>>, &'static str> {
        if self.extra_screenshots.is_empty() {
            // Existing single-image drafts must retry with their original bytes.
            return self.screenshot.as_deref().map(decode_png).transpose();
        }
        if self.screenshot.is_none() || self.extra_screenshots.len() >= MAX_SCREENSHOTS {
            return Err(LIMIT);
        }
        let columns = if self.extra_screenshots.len() == 1 {
            1
        } else {
            2
        };
        let mut tiles = Vec::new();
        for item in self.screenshots() {
            let image = decode(&decode_png(item)?)?;
            let w = 1800 / columns;
            let h = 540;
            let tile = if image.width() > w || image.height() > h {
                image.thumbnail(w, h)
            } else {
                image
            };
            tiles.push(tile.into_rgba8());
        }
        let width = tiles.iter().map(|i| i.width()).max().ok_or(INVALID)?;
        let height = tiles.iter().map(|i| i.height()).max().ok_or(INVALID)?;
        let mut sheet = RgbaImage::from_pixel(
            (width + 8) * columns - 8,
            height * 2 + 8,
            Rgba([32, 32, 32, 255]),
        );
        for (index, tile) in tiles.iter().enumerate() {
            let x = index as u32 % columns * (width + 8) + (width - tile.width()) / 2;
            let y = index as u32 / columns * (height + 8) + (height - tile.height()) / 2;
            image::imageops::overlay(&mut sheet, tile, x.into(), y.into());
        }
        encode(sheet).map(Some)
    }
}

/// Bind the cached upload to the selected frames, including their order.
/// A damaged draft must never publish pixels missing from its previews.
#[derive(Deserialize, Serialize)]
pub(super) struct Upload {
    png: String,
    checksum: [u8; 32],
}

impl Upload {
    pub(super) fn new(report: &Report, bytes: &[u8]) -> Self {
        let png = STANDARD.encode(bytes);
        Self {
            checksum: Self::checksum(report, &png),
            png,
        }
    }

    fn checksum(report: &Report, png: &str) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        for item in report.screenshots() {
            hash.update(item);
            hash.update([0]);
        }
        hash.update(png);
        hash.finalize().into()
    }

    pub(super) fn restore(&self, report: &Report) -> Result<Vec<u8>, &'static str> {
        if Self::checksum(report, &self.png) != self.checksum {
            return Err("The saved PNG has changed. Remove the screenshots and review the report.");
        }
        decode_png(&self.png)
    }
}
