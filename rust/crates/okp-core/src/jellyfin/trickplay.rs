//! A Direct Play reader owns one optional Jellyfin Trickplay source. Hover
//! and chapter requests share a sheet without seeking or reopening the media.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use image::{DynamicImage, ImageDecoder, codecs::jpeg::JpegDecoder};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::direct::{has_pending_preview, is_direct_play};
use super::server::{Failure, Server};
use crate::seek_preview::{PREVIEW_THUMB_WIDTH as WIDTH, bgrx_thumbnail};

type Sources = HashMap<String, Weak<Source>>;

fn sources() -> MutexGuard<'static, Sources> {
    static SOURCES: LazyLock<Mutex<Sources>> = LazyLock::new(Mutex::default);
    SOURCES.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct PreviewLease {
    location: String,
    source: Arc<Source>,
}

impl PreviewLease {
    pub(super) fn register(
        location: &str,
        server: Weak<Server>,
        item: Uuid,
        version: Uuid,
    ) -> Self {
        let source = Arc::new(Source {
            server,
            item,
            version,
            disabled: AtomicBool::new(false),
            grid: OnceLock::new(),
            cache: Mutex::default(),
        });
        sources().insert(location.to_owned(), Arc::downgrade(&source));
        Self {
            location: location.to_owned(),
            source,
        }
    }
}

#[cfg(test)]
pub(super) fn knows(location: &str) -> bool {
    sources()
        .get(location)
        .is_some_and(|it| it.strong_count() > 0)
}

impl Drop for PreviewLease {
    fn drop(&mut self) {
        self.source.disabled.store(true, Ordering::Release);
        // The row can be open again already.
        let mut sources = sources();
        let own = |it: &Weak<Source>| it.ptr_eq(&Arc::downgrade(&self.source));
        if sources.get(&self.location).is_some_and(own) {
            sources.remove(&self.location);
        }
    }
}

struct Source {
    server: Weak<Server>,
    item: Uuid,
    version: Uuid,
    disabled: AtomicBool,
    // The UI can read an already discovered interval without waiting for I/O.
    grid: OnceLock<Grid>,
    cache: Mutex<Cache>,
}

#[derive(Default)]
struct Cache {
    sheet: Option<(u32, DynamicImage)>,
    retry_after: Option<Instant>,
}

fn active(location: &str) -> Option<(Arc<Source>, Arc<Server>)> {
    let source = sources().get(location)?.upgrade()?;
    let server = source.server.upgrade()?;
    (!server.stopped() && !source.disabled.load(Ordering::Acquire)).then_some((source, server))
}

/// A pending or open handoff can offer frames until the selected version is
/// known to lack a valid index. This check never opens a connection.
pub fn has_trickplay_source(location: &str) -> bool {
    is_direct_play(location) && (has_pending_preview(location) || active(location).is_some())
}

/// Quantize to the server's actual frame interval once the first preview has
/// loaded the index. Never wait for the worker's sheet cache on the UI thread.
pub fn trickplay_time(location: &str, seconds: f64) -> Option<f64> {
    let (source, _) = active(location)?;
    let grid = source.grid.get()?;
    Some(grid.time(grid.frame(seconds)?))
}

/// Worker only. Return the same 160×90 BGRx surface as the local decoder.
pub fn trickplay_preview(location: &str, seconds: f64) -> Option<Vec<u8>> {
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    preview(location, |grid| grid.frame(seconds))
}

/// Worker only. Return the first 160×90 BGRx sample inside the chapter in
/// seconds. The final chapter can have an unknown end.
pub fn chapter_frame(location: &str, start: f64, end: Option<f64>) -> Option<Vec<u8>> {
    if !start.is_finite() || start < 0.0 || end.is_some_and(|t| !t.is_finite() || t <= start) {
        return None;
    }
    preview(location, |grid| {
        // Hover rounds down and clamps at the last cell. Advance past any
        // earlier sample, including a clamped one beyond the end of the grid.
        let mut frame = grid.frame(start)?;
        if grid.time(frame) < start {
            frame += 1;
        }
        (frame < grid.thumbnail_count && end.is_none_or(|t| grid.time(frame) < t)).then_some(frame)
    })
}

fn preview(location: &str, select: impl FnOnce(&Grid) -> Option<u32>) -> Option<Vec<u8>> {
    let (source, server) = active(location)?;
    let mut cache = source.cache.lock().ok()?;
    if cache
        .retry_after
        .is_some_and(|until| until > Instant::now())
        || source.disabled.load(Ordering::Acquire)
    {
        return None;
    }
    let frame = match source.preview(&server, &mut cache, select) {
        Ok(frame) => frame,
        // A chapter between samples should never throttle the next request.
        Err(Failure::InvalidRequest) => return None,
        Err(Failure::Expired | Failure::Denied) => {
            source.disabled.store(true, Ordering::Release);
            cache.sheet = None;
            return None;
        }
        Err(_) => {
            // Do not issue a request on every pointer move during an outage.
            cache.retry_after = Some(Instant::now() + Duration::from_secs(5));
            return None;
        }
    };
    (!server.stopped() && !source.disabled.load(Ordering::Acquire)).then_some(frame)
}

impl Source {
    fn preview(
        &self,
        server: &Server,
        cache: &mut Cache,
        select: impl FnOnce(&Grid) -> Option<u32>,
    ) -> Result<Vec<u8>, Failure> {
        if self.grid.get().is_none() {
            let id = self.item.simple().to_string();
            let bytes = server.preview_bytes("/Items", &[("ids", &id), ("fields", "Trickplay")])?;
            let Some(grid) = self.select_grid(&bytes) else {
                self.disabled.store(true, Ordering::Release);
                return Err(Failure::InvalidReply);
            };
            let _ = self.grid.set(grid);
        }
        let grid = self.grid.get().ok_or(Failure::InvalidReply)?;
        let frame = select(grid).ok_or(Failure::InvalidRequest)?;
        let index = frame / (grid.tile_width * grid.tile_height);
        if let Some((cached, image)) = &cache.sheet
            && *cached == index
        {
            return Ok(grid.crop(image, frame));
        }
        if self.disabled.load(Ordering::Acquire) {
            return Err(Failure::Expired);
        }
        // Retain at most one decoded sheet, including while replacing it.
        cache.sheet = None;
        let sheet = grid.sheet(server, self.item, self.version, index)?;
        let pixels = grid.crop(&sheet, frame);
        cache.sheet = Some((index, sheet));
        Ok(pixels)
    }

    fn select_grid(&self, bytes: &[u8]) -> Option<Grid> {
        let data: Value = serde_json::from_slice(bytes).ok()?;
        let row = data["Items"].as_array()?.iter().find(|row| {
            row["Id"].as_str().and_then(|id| Uuid::parse_str(id).ok()) == Some(self.item)
        })?;
        Grid::candidates(row, self.version)?
            .min_by_key(|g| (g.width < WIDTH as u32, g.width.abs_diff(WIDTH as u32)))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Grid {
    width: u32,
    height: u32,
    tile_width: u32,
    tile_height: u32,
    thumbnail_count: u32,
    interval: u32,
}

/// A whole day with a preview every second. The count comes from the server
/// and decides how many sheets the scene worker asks for.
const MAX_THUMBNAILS: u32 = 24 * 60 * 60;

impl Grid {
    // Alternate editions may have unrelated timelines. Never substitute
    // the parent item's thumbnails or the first version in the response.
    fn candidates(row: &Value, version: Uuid) -> Option<impl Iterator<Item = Self>> {
        let (_, widths) = row["Trickplay"]
            .as_object()?
            .iter()
            .find(|(key, _)| Uuid::parse_str(key).ok() == Some(version))?;
        Some(widths.as_object()?.iter().filter_map(|(width, value)| {
            let grid = Grid::deserialize(value).ok()?;
            (grid.width == width.parse::<u32>().ok()? && grid.valid()).then_some(grid)
        }))
    }

    #[cfg_attr(not(feature = "faces"), allow(dead_code))]
    pub(super) fn versions(row: &Value) -> Vec<Uuid> {
        row["Trickplay"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(key, _)| Uuid::parse_str(key).ok())
            .collect()
    }

    #[cfg_attr(not(feature = "faces"), allow(dead_code))]
    /// The sharpest previews of this exact version.
    pub(super) fn of(row: &Value, version: Uuid) -> Option<Self> {
        Self::candidates(row, version)?.max_by_key(|grid| grid.width)
    }

    #[cfg_attr(not(feature = "faces"), allow(dead_code))]
    pub(super) fn seconds(&self) -> f64 {
        f64::from(self.interval) / 1000.0
    }

    #[cfg_attr(not(feature = "faces"), allow(dead_code))]
    pub(super) fn sheets(&self) -> u32 {
        self.thumbnail_count
            .div_ceil(self.tile_width * self.tile_height)
    }

    pub(super) fn sheet(
        &self,
        server: &Server,
        item: Uuid,
        version: Uuid,
        index: u32,
    ) -> Result<DynamicImage, Failure> {
        let path = format!(
            "/Videos/{}/Trickplay/{}/{index}.jpg",
            item.simple(),
            self.width
        );
        let version = version.simple().to_string();
        let bytes = server.preview_bytes(&path, &[("mediaSourceId", &version)])?;
        self.decode(bytes).ok_or(Failure::InvalidReply)
    }

    #[cfg_attr(not(feature = "faces"), allow(dead_code))]
    /// Every frame on one sheet with its position in the film.
    pub(super) fn cells<'a>(
        &'a self,
        sheet: &'a DynamicImage,
        index: u32,
    ) -> impl Iterator<Item = (u32, image::RgbImage)> + 'a {
        let count = self.tile_width * self.tile_height;
        let first = index.saturating_mul(count);
        (first..self.thumbnail_count.min(first.saturating_add(count))).map(move |frame| {
            let left = (frame % self.tile_width) * self.width;
            let top = (frame / self.tile_width % self.tile_height) * self.height;
            let cell = sheet.crop_imm(left, top, self.width, self.height);
            (frame, cell.to_rgb8())
        })
    }

    fn valid(&self) -> bool {
        // Bound both the full JPEG and a single cell before decoding, cropping
        // or multiplying untrusted dimensions. Default sheets are 3200×1800.
        let width = self.width.saturating_mul(self.tile_width);
        let height = self.height.saturating_mul(self.tile_height);
        (1..=8192).contains(&width)
            && (1..=8192).contains(&height)
            && width * height <= 8 * 1024 * 1024
            && self.width <= 2048
            && self.height <= 2048
            && (1..=MAX_THUMBNAILS).contains(&self.thumbnail_count)
            && self.interval > 0
    }

    fn time(&self, frame: u32) -> f64 {
        f64::from(frame) * f64::from(self.interval) / 1000.0
    }

    fn frame(&self, seconds: f64) -> Option<u32> {
        if !seconds.is_finite() || seconds < 0.0 {
            return None;
        }
        // Clamp the exact end of playback to a real cell on the final sheet.
        let index = ((seconds * 1000.0 + 1e-7) / f64::from(self.interval)).floor() as u32;
        Some(index.min(self.thumbnail_count - 1))
    }

    fn decode(&self, bytes: Vec<u8>) -> Option<DynamicImage> {
        let decoder = JpegDecoder::new(Cursor::new(bytes)).ok()?;
        if decoder.dimensions() != (self.width * self.tile_width, self.height * self.tile_height) {
            return None;
        }
        DynamicImage::from_decoder(decoder).ok()
    }

    fn crop(&self, image: &DynamicImage, frame: u32) -> Vec<u8> {
        let left = (frame % self.tile_width) * self.width;
        let top = (frame / self.tile_width % self.tile_height) * self.height;
        bgrx_thumbnail(&image.crop_imm(left, top, self.width, self.height))
    }
}
