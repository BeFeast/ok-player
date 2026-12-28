//! One frame of a video that the server has no picture for. A decoder without a window
//! or sound opens the address once, looks at a few places and is gone.

use okp_core::poster_frame::{PosterFrameScorer, PosterVerdict};
use okp_mpv::{Mpv, MpvEvent, RawScreenshot};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Everything together: a server that wakes a disk, and up to three places.
const LIMIT: Duration = Duration::from_secs(25);
/// Where to look, as parts of the video; the first bright one is taken.
const PLACES: [f64; 3] = [0.15, 0.38, 0.62];
/// Fits a card and the page of the video on a 2x display.
const SIZE: (u32, u32) = (1024, 576);

/// Blocks: for a worker thread. A JPEG, or none when `stop` was set or nothing can be shown.
pub(crate) fn take(location: &str, stop: &AtomicBool) -> Option<Vec<u8>> {
    let begun = Instant::now();
    let options = [
        ("ao", "null"),
        ("aid", "no"),
        ("sid", "no"),
        ("sub-auto", "no"),
        ("audio-file-auto", "no"),
        ("pause", "yes"),
        // The nearest key frame, and nothing read ahead of it.
        ("hr-seek", "no"),
        ("cache", "no"),
        ("demuxer-readahead-secs", "0"),
    ]
    .map(|(name, value)| (name.to_owned(), value.to_owned()));
    let mut mpv = Mpv::new_headless_with_options(&options).ok()?;
    mpv.start_event_pump_without_audio_devices();
    let start = format!("{}%", PLACES[0] * 100.0);
    mpv.load_with_file_options_sync(location, &[("start", start)])
        .ok()?;
    let mut scorer = PosterFrameScorer::new();
    let mut best = None;
    let mut place = 0;
    'places: while begun.elapsed() < LIMIT {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        for event in mpv.take_lifecycle_events() {
            match event {
                MpvEvent::PlaybackRestart { .. } => {
                    mpv.screenshot_raw_async_with_userdata(false, place as u64 + 1)
                        .ok()?;
                }
                MpvEvent::ScreenshotRawReply { frame, .. } => {
                    let luma = okp_core::image_luma::mean_bgra(
                        &frame.bgr0,
                        okp_core::image_luma::DEFAULT_STRIDE,
                    );
                    scorer.observe(place as f64, luma);
                    if matches!(scorer.verdict(), PosterVerdict::Usable { offset, .. } if offset == place as f64)
                    {
                        best = Some(frame);
                    }
                    place += 1;
                    let length = mpv.observed_playback_state().duration;
                    let (Some(part), Some(length)) = (PLACES.get(place), length) else {
                        break 'places;
                    };
                    if scorer.is_satisfied() || mpv.seek_absolute(length * part).is_err() {
                        break 'places;
                    }
                }
                MpvEvent::CommandReply { .. } | MpvEvent::EndFile { .. } | MpvEvent::Shutdown => {
                    break 'places;
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    jpeg(&best?)
}

fn jpeg(frame: &RawScreenshot) -> Option<Vec<u8>> {
    let row = frame.width as usize * 4;
    let mut rgb = Vec::with_capacity(row / 4 * 3 * frame.height as usize);
    for line in frame
        .bgr0
        .chunks(frame.stride.max(1))
        .take(frame.height as usize)
    {
        for pixel in line.get(..row)?.as_chunks::<4>().0 {
            rgb.extend([pixel[2], pixel[1], pixel[0]]);
        }
    }
    let picture = image::RgbImage::from_raw(frame.width, frame.height, rgb)?;
    let (width, height) = SIZE;
    let picture = image::DynamicImage::from(picture).resize(
        width,
        height,
        image::imageops::FilterType::Triangle,
    );
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 85)
        .encode_image(&picture)
        .ok()?;
    Some(bytes)
}
