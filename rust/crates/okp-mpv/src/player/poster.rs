//! Headless frame sampling on a dedicated libmpv instance. The caller owns the
//! background job and the image cache; playback is never touched.
use std::time::{Duration, Instant};

use okp_core::image_luma::{DEFAULT_STRIDE, mean_bgra};
use okp_core::local_artwork::LocalPoster;
pub use okp_core::local_artwork::{POSTER_HEIGHT, POSTER_WIDTH};
use okp_core::poster_frame::{PosterFrameScorer, PosterVerdict, poster_sample_offsets};

use super::{Mpv, ffi, upright::source_rotation};

mod frugal;
use frugal::Frugal;

pub const MARKER_THUMB_WIDTH: usize = 160;
pub const MARKER_THUMB_HEIGHT: usize = 90;

/// A fingerprint for a local media file and its eligible artwork revisions.
pub fn history_poster_key(path: &str) -> Option<String> {
    Some(LocalPoster::discover(path)?.key())
}

/// What came of an attempt to make a poster.
#[derive(Debug, PartialEq, Eq)]
pub enum PosterSample {
    /// A 384×216 native-order RGBx frame.
    Picture(Vec<u8>),
    /// The file was read and has no usable frame. It will not have one until it changes.
    Nothing,
    /// The file could not be read in time or at all, or asked for too much.
    Unanswered,
}

/// All that one picture may take from a network volume.
const NETWORK_BYTES: u64 = 64 * 1024 * 1024;
const PATIENCE: Duration = Duration::from_secs(6);
/// Up to this many seconds a clip can be shorter than the distance of its key frames.
const SHORT_CLIP: f64 = 30.0;

fn create_headless_decoder(frugal: bool) -> Option<Mpv> {
    let mut options = vec![
        ("aid", "no"),
        ("sid", "no"),
        ("pause", "yes"),
        ("keep-open", "yes"),
        ("hr-seek", "yes"),
        // libmpv's software renderer never rotates, yet `vo_libmpv` declares that it can,
        // so for a source with 90° display rotation it crops the unrotated image with a
        // rotated rectangle and aborts in `mp_image_crop` (every portrait phone video).
        // The decoder renders the stored frame as is and `render_upright` turns it.
        ("video-rotate", "no"),
        // `render_upright` asks for the frame at its own aspect and crops it here, so
        // libmpv never computes a pan-and-scan crop of its own.
        ("keepaspect", "no"),
        ("osd-level", "0"),
        ("autoload-files", "no"),
        ("audio-display", "no"),
        ("access-references", "no"),
        ("demuxer-lavf-o", "protocol_whitelist=file"),
    ];
    if frugal {
        // One frame needs a tenth of what is read ahead for playback. The key frame before
        // the asked moment does as well: the exact one takes all that lies in between.
        options.retain(|(name, _)| *name != "hr-seek");
        options.extend([
            ("cache", "no"),
            ("demuxer-readahead-secs", "0"),
            ("hr-seek", "no"),
        ]);
    }
    let options = options
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect::<Vec<_>>();
    // A poster job runs after the primary engine has set LC_NUMERIC.
    // Creating a worker decoder must avoid mutating the process locale.
    let mut decoder = Mpv::create_uninitialized_handle().ok()?;
    decoder
        .configure_before_initialize("no", "libmpv", &options)
        .ok()?;
    // The bundled macOS mpv has no scripting support and omits these options.
    // Disable them only on builds that expose them.
    for name in ["load-scripts", "ytdl"] {
        decoder.set_option_if_supported(name, "no").ok()?;
    }
    let mut decoder = decoder.initialize().ok()?;
    decoder.create_software_render_context().ok()?;
    Some(decoder)
}

/// What the isolated decoder opens for a verified `file`: the open descriptor itself,
/// or the original path on Windows, where mpv has no equivalent of `fd://`.
fn decoder_source(file: &std::fs::File, path: &str) -> String {
    #[cfg(unix)]
    {
        let _ = path;
        format!("fd://{}", std::os::fd::AsRawFd::as_raw_fd(file))
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        path.to_owned()
    }
}

/// Produce a 384×216 native-order RGBx frame, or keep the caller's fallback.
pub fn decode_history_poster(path: &str, duration: f64) -> Option<Vec<u8>> {
    match sample_history_poster(path, duration) {
        PosterSample::Picture(frame) => Some(frame),
        PosterSample::Nothing | PosterSample::Unanswered => None,
    }
}

/// [`decode_history_poster`] that tells a video without a usable frame from one that
/// could not be read now. A file on a network volume is read sparingly.
pub fn sample_history_poster(path: &str, duration: f64) -> PosterSample {
    match LocalPoster::discover(path) {
        Some(source) => sample(
            &source,
            path,
            duration,
            (NETWORK_BYTES, PATIENCE),
            create_headless_decoder,
        ),
        None => PosterSample::Unanswered,
    }
}

fn sample(
    source: &LocalPoster,
    path: &str,
    duration: f64,
    (most, patience): (u64, Duration),
    decoder: fn(bool) -> Option<Mpv>,
) -> PosterSample {
    if let Some(cover) = source.artwork() {
        return PosterSample::Picture(cover);
    }
    // An audio file has no frames to look for.
    if source.is_audio() {
        return PosterSample::Nothing;
    }
    let Some(file) = source.open_video() else {
        return PosterSample::Unanswered;
    };
    let deadline = Instant::now() + patience;
    // Both the descriptor and `frugal` outlive the decoder that reads through them.
    let (frame, refused) = if source.is_on_network() {
        let Some(frugal) = Frugal::new(file, most, deadline) else {
            return PosterSample::Unanswered;
        };
        // Without a decoder nothing is known of the film.
        let Some(mut decoder) = decoder(true).filter(|it| frugal.serve(it).is_some()) else {
            return PosterSample::Unanswered;
        };
        let once_more = || !frugal.has_refused();
        let frame = sample_frame(
            &mut decoder,
            frugal::LOCATION,
            duration,
            deadline,
            once_more,
        );
        drop(decoder);
        (frame, frugal.has_refused())
    } else {
        // fd:// borrows the verified file. Keep it open until the decoder is
        // destroyed so a replacement at the original path cannot redirect mpv.
        let location = decoder_source(&file, path);
        let Some(mut decoder) = decoder(false) else {
            return PosterSample::Unanswered;
        };
        // The frames it has seen were the exact ones.
        let frame = sample_frame(&mut decoder, &location, duration, deadline, || false);
        (frame, false)
    };
    match frame {
        Some(frame) => PosterSample::Picture(frame),
        None if refused || Instant::now() >= deadline => PosterSample::Unanswered,
        None => PosterSample::Nothing,
    }
}

fn sample_frame(
    decoder: &mut Mpv,
    path: &str,
    duration: f64,
    deadline: Instant,
    exact_too: impl Fn() -> bool,
) -> Option<Vec<u8>> {
    // A new library item has no playback history. Probe on the isolated
    // decoder so the ordinary frame selection also works for short clips.
    let duration = if duration.is_finite() && duration > 0.0 {
        duration
    } else {
        decoder.load_with_file_options_sync(path, &[]).ok()?;
        if !wait_for_poster_frame(decoder, deadline) {
            return None;
        }
        let measured = decoder.reader().get_double("duration").ok().flatten();
        match measured {
            Some(seconds) if seconds.is_finite() && seconds > 0.0 => seconds,
            _ => {
                // A file with no duration may not seek. Keep a usable first frame.
                let first = render_upright(decoder, POSTER_WIDTH, POSTER_HEIGHT)?;
                let mut scorer = PosterFrameScorer::new();
                scorer.observe(0.0, mean_bgra(&first, DEFAULT_STRIDE));
                if matches!(scorer.verdict(), PosterVerdict::Usable { .. }) {
                    return Some(first);
                }
                0.0
            }
        }
    };
    let mut best = Vec::new();
    let mut scorer = PosterFrameScorer::new();
    let mut previous = None;
    let offsets = poster_sample_offsets(duration);
    let looks = offsets.iter().map(|offset| (*offset, false));
    // A short clip can have one key frame, the black one it opens with. In a long film
    // seven of them have answered, and an exact look could take all that one may read.
    let short = duration > 0.0 && duration <= SHORT_CLIP;
    let exact = [0.38, 0.5].map(|part| (duration * part, true));
    for (offset, exact) in looks.chain(exact.into_iter().filter(|_| short)) {
        if previous == Some(offset) && !exact {
            continue;
        }
        if exact && (!best.is_empty() || !exact_too()) {
            break;
        }
        previous = Some(offset);
        // A fresh load with an exact start gives each restarted decoder a single
        // frame boundary. Waiting on a timer alone can capture a preceding sample.
        let mut options = vec![("start", offset.to_string())];
        if exact {
            options.push(("hr-seek", "yes".to_owned()));
        }
        if decoder.load_with_file_options_sync(path, &options).is_err()
            || !wait_for_poster_frame(decoder, deadline)
        {
            break;
        }
        let Some(candidate) = render_upright(decoder, POSTER_WIDTH, POSTER_HEIGHT) else {
            break;
        };
        scorer.observe(offset, mean_bgra(&candidate, DEFAULT_STRIDE));
        if matches!(scorer.verdict(), PosterVerdict::Usable { offset: winner, .. } if winner == offset)
        {
            best.clone_from(&candidate);
        }
        if scorer.is_satisfied() {
            break;
        }
    }
    (!best.is_empty()).then_some(best)
}

/// Decode one 160×90 native-order RGBx thumbnail at `time` seconds for a chapter or
/// bookmark marker, without disturbing the live playback instance.
pub fn decode_frame_at(path: &str, time: f64) -> Option<Vec<u8>> {
    // The markers belong to the film that plays, and would take the line from it. One thread
    // makes them all, so it must not wait for a volume that is silent either.
    frame_of(&LocalPoster::discover_local(path)?, path, time)
}

fn frame_of(source: &LocalPoster, path: &str, time: f64) -> Option<Vec<u8>> {
    if !time.is_finite() || time < 0.0 {
        return None;
    }
    let file = source.open_video()?;
    let path = &decoder_source(&file, path);
    let mut decoder = create_headless_decoder(false)?;
    let deadline = Instant::now() + PATIENCE;
    if decoder
        .load_with_file_options_sync(path, &[("start", format!("{time:.3}"))])
        .is_err()
        || !wait_for_poster_frame(&decoder, deadline)
    {
        return None;
    }
    render_upright(&mut decoder, MARKER_THUMB_WIDTH, MARKER_THUMB_HEIGHT)
}

/// The largest side a poster render asks libmpv for, so an extreme aspect ratio cannot
/// request an unbounded buffer before the crop.
const MAX_RENDER_SIDE: usize = 4096;

/// Render the decoder's current frame upright and centre-cropped to `width`×`height`
/// native-order RGBx, the way a pan-and-scan fill would show it.
///
/// The decoder runs with `video-rotate=no`, so libmpv draws the frame as stored. The
/// display rotation is the decoded frame's own, from `video-dec-params`, which ignores that
/// override. FFmpeg 6, which the macOS player ships, leaves it out of the frame, so then the
/// container's counts, in mpv's own order. The display size comes from `video-params`. The
/// frame is rendered at the size that covers the target once turned upright, then rotated
/// and cropped here.
fn render_upright(decoder: &mut Mpv, width: usize, height: usize) -> Option<Vec<u8>> {
    let rotate = decoder
        .reader()
        .get_i64("video-dec-params/rotate")
        .ok()
        .flatten()
        .filter(|degrees| *degrees != 0)
        .unwrap_or_else(|| source_rotation(&decoder.reader()));
    let display = |name: &str| {
        decoder
            .reader()
            .get_i64(name)
            .ok()
            .flatten()
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| *value > 0)
    };
    let source = display("video-params/dw").zip(display("video-params/dh"));
    let plan = UprightPlan::new(width, height, source, rotate);
    let mut stored = vec![0; plan.render_width * plan.render_height * 4];
    decoder
        .render_software(
            plan.render_width as i32,
            plan.render_height as i32,
            plan.render_width * 4,
            &mut stored,
        )
        .ok()?;
    #[cfg(target_endian = "big")]
    for pixel in stored.as_chunks_mut::<4>().0 {
        pixel.reverse();
    }
    Some(plan.apply(&stored))
}

/// How a stored frame becomes an upright, centre-cropped `width`×`height` image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UprightPlan {
    width: usize,
    height: usize,
    /// Clockwise quarter turns that bring the stored frame upright (0–3).
    quarter_turns: usize,
    /// The size libmpv renders the stored, unrotated frame at.
    render_width: usize,
    render_height: usize,
}

impl UprightPlan {
    /// `source` is the stored frame's display size; `rotate` is libmpv's clockwise display
    /// rotation in degrees. Without a known size the frame is rendered at the target size.
    fn new(width: usize, height: usize, source: Option<(usize, usize)>, rotate: i64) -> Self {
        let quarter_turns = match rotate.rem_euclid(360) {
            45..=134 => 1,
            135..=224 => 2,
            225..=314 => 3,
            _ => 0,
        };
        let sideways = quarter_turns % 2 == 1;
        let (render_width, render_height) = match source {
            Some((stored_width, stored_height)) => {
                // Upright shape of the frame, then the smallest scale that covers the target.
                let (upright_width, upright_height) = if sideways {
                    (stored_height, stored_width)
                } else {
                    (stored_width, stored_height)
                };
                let scale = (width as f64 / upright_width as f64)
                    .max(height as f64 / upright_height as f64);
                // The epsilon keeps an exact fit (384.000…01) from rounding up a pixel.
                let side = |stored: usize| {
                    ((stored as f64 * scale - 1e-6).ceil() as usize).clamp(1, MAX_RENDER_SIDE)
                };
                (side(stored_width), side(stored_height))
            }
            None if sideways => (height, width),
            None => (width, height),
        };
        Self {
            width,
            height,
            quarter_turns,
            render_width,
            render_height,
        }
    }

    /// Turn a `render_width`×`render_height` RGBx frame upright and crop its centre.
    fn apply(&self, stored: &[u8]) -> Vec<u8> {
        let (stored_width, stored_height) = (self.render_width, self.render_height);
        let (upright_width, upright_height) = if self.quarter_turns % 2 == 1 {
            (stored_height, stored_width)
        } else {
            (stored_width, stored_height)
        };
        let left = upright_width.saturating_sub(self.width) / 2;
        let top = upright_height.saturating_sub(self.height) / 2;
        let mut output = vec![0; self.width * self.height * 4];
        for y in 0..self.height.min(upright_height) {
            for x in 0..self.width.min(upright_width) {
                let (ux, uy) = (x + left, y + top);
                // The stored pixel shown at upright (ux, uy) after the clockwise turn.
                let (sx, sy) = match self.quarter_turns {
                    1 => (uy, stored_height - 1 - ux),
                    2 => (stored_width - 1 - ux, stored_height - 1 - uy),
                    3 => (stored_width - 1 - uy, ux),
                    _ => (ux, uy),
                };
                let from = (sy * stored_width + sx) * 4;
                let to = (y * self.width + x) * 4;
                output[to..to + 4].copy_from_slice(&stored[from..from + 4]);
            }
        }
        output
    }
}

fn wait_for_poster_frame(decoder: &Mpv, deadline: Instant) -> bool {
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        // This instance has no event pump. libmpv owns the event until the next wait.
        let event =
            unsafe { &*ffi::mpv_wait_event(decoder.handle.as_ptr(), remaining.as_secs_f64()) };
        match event.event_id {
            ffi::MPV_EVENT_PLAYBACK_RESTART => return true,
            // The file before this one ends too, though not by an error.
            ffi::MPV_EVENT_END_FILE
                if unsafe { event.data.cast::<ffi::mpv_event_end_file>().as_ref() }
                    .is_some_and(|end| end.reason == ffi::MPV_END_FILE_REASON_ERROR) =>
            {
                return false;
            }
            ffi::MPV_EVENT_NONE | ffi::MPV_EVENT_SHUTDOWN => return false,
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_test_fixtures::unique_temp_dir;

    #[test]
    fn history_poster_decodes_real_video_and_keeps_black_video_as_fallback() {
        let root = unique_temp_dir("okp-history-poster");
        let fixture = |path: &str, luma: u8| {
            let path = root.path().join(path);
            let mut bytes = b"YUV4MPEG2 W32 H18 F10:1 Ip A1:1 C420jpeg\n".to_vec();
            let chroma = [128; 32 * 18 / 2];
            for _ in 0..80 {
                bytes.extend(b"FRAME\n");
                bytes.extend([luma; 32 * 18]);
                bytes.extend(chroma);
            }
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let bright = fixture("bright.y4m", 192);
        let black = fixture("black.y4m", 16);
        let pixels = decode_history_poster(bright.to_str().unwrap(), 8.0)
            .expect("the headless decoder should return a lit video frame");
        assert_eq!(pixels.len(), POSTER_WIDTH * POSTER_HEIGHT * 4);
        assert!(mean_bgra(&pixels, DEFAULT_STRIDE) > 100.0);
        assert!(decode_history_poster(black.to_str().unwrap(), 8.0).is_none());

        let marker = decode_frame_at(bright.to_str().unwrap(), 2.0)
            .expect("marker thumbnail decoder should return a frame at timestamp");
        assert_eq!(marker.len(), MARKER_THUMB_WIDTH * MARKER_THUMB_HEIGHT * 4);
        assert!(mean_bgra(&marker, DEFAULT_STRIDE) > 100.0);
        assert!(decode_frame_at(bright.to_str().unwrap(), -1.0).is_none());
        assert!(decode_frame_at(bright.to_str().unwrap(), f64::NAN).is_none());
    }

    /// Forty lit seconds, a key frame every ten, each second a quarter of a megabyte.
    fn long_clip(root: &std::path::Path) -> String {
        let path = root.join("long.mkv");
        let made = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("color=c=white:s=320x180:r=10:d=40,noise=alls=60:allf=t")
            .args(["-c:v", "mpeg4", "-g", "100", "-b:v", "2M", "-minrate", "2M"])
            .args(["-maxrate", "2M", "-bufsize", "2M"])
            .arg(&path)
            .status()
            .expect("ffmpeg is required for this test");
        assert!(made.success());
        path.to_str().unwrap().to_owned()
    }

    fn on_network(path: &str) -> LocalPoster<'_> {
        LocalPoster::discover_on(path, |_| true).unwrap()
    }

    #[test]
    fn a_picture_from_a_network_volume_reads_a_part_of_the_film() {
        let root = unique_temp_dir("okp-network-poster");
        let clip = long_clip(root.path());
        let size = std::fs::metadata(&clip).unwrap().len();
        let source = on_network(&clip);
        let frugal = Frugal::new(source.open_video().unwrap(), NETWORK_BYTES, soon()).unwrap();
        let mut decoder = create_headless_decoder(true).unwrap();
        frugal.serve(&decoder).unwrap();
        let frame = sample_frame(&mut decoder, frugal::LOCATION, 40.0, soon(), || false).unwrap();
        assert!(mean_bgra(&frame, DEFAULT_STRIDE) > 100.0);
        assert!(!frugal.has_refused());
        let read = frugal.bytes();
        assert!(read > 0 && read < size / 8, "{read} of {size} bytes");
    }

    fn attempt(
        source: &LocalPoster,
        path: &str,
        duration: f64,
        most: u64,
        patience: Duration,
    ) -> PosterSample {
        sample(
            source,
            path,
            duration,
            (most, patience),
            create_headless_decoder,
        )
    }

    #[test]
    fn a_decoder_that_did_not_start_says_nothing_about_the_film() {
        let root = unique_temp_dir("okp-network-no-decoder");
        let clip = long_clip(root.path());
        for network in [true, false] {
            let source = LocalPoster::discover_on(&clip, |_| network).unwrap();
            assert_eq!(
                sample(&source, &clip, 40.0, (NETWORK_BYTES, PATIENCE), |_| None),
                PosterSample::Unanswered
            );
        }
    }

    fn soon() -> Instant {
        Instant::now() + PATIENCE
    }

    #[test]
    fn a_film_on_a_network_volume_goes_through_the_frugal_reader() {
        let root = unique_temp_dir("okp-network-sample");
        let clip = long_clip(root.path());
        let local = LocalPoster::discover(&clip).unwrap();
        // Nothing may be read, which only a file on a network volume notices.
        assert!(matches!(
            attempt(&local, &clip, 40.0, 0, PATIENCE),
            PosterSample::Picture(_)
        ));
        let network = on_network(&clip);
        assert_eq!(
            attempt(&network, &clip, 40.0, 0, PATIENCE),
            PosterSample::Unanswered
        );
        assert!(matches!(
            attempt(&network, &clip, 40.0, NETWORK_BYTES, PATIENCE),
            PosterSample::Picture(_)
        ));
    }

    /// Like a clip of a few seconds that fades in: its one key frame is black.
    #[test]
    fn a_short_clip_that_opens_in_black_gets_an_exact_frame() {
        let root = unique_temp_dir("okp-network-fade");
        for (name, light, expected, length) in [
            ("fade.mkv", "between(n\\,0\\,9)", true, 8),
            ("dark.mkv", "1", false, 8),
            // Black at every key frame and lit between them.
            ("long.mkv", "eq(mod(n\\,100)\\,0)", false, 40),
        ] {
            let path = root.path().join(name);
            let made = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
                .arg(format!(
                    "color=c=white:s=64x36:r=10:d={length},drawbox=color=black:t=fill:enable='{light}'"
                ))
                .args(["-c:v", "mpeg4", "-g", "100", "-sc_threshold", "1000000000"])
                .arg(&path)
                .status()
                .expect("ffmpeg is required for this test");
            assert!(made.success());
            let clip = path.to_str().unwrap();
            let sampled = attempt(
                &on_network(clip),
                clip,
                f64::from(length),
                NETWORK_BYTES,
                PATIENCE,
            );
            assert_eq!(
                matches!(sampled, PosterSample::Picture(_)),
                expected,
                "{name}"
            );
            if !expected {
                assert_eq!(sampled, PosterSample::Nothing);
            }
        }
    }

    #[test]
    fn the_reader_stops_at_its_limit_and_at_its_time() {
        let root = unique_temp_dir("okp-network-limit");
        let clip = long_clip(root.path());
        let source = on_network(&clip);
        let limited = Frugal::new(source.open_video().unwrap(), 100_000, soon()).unwrap();
        let mut decoder = create_headless_decoder(true).unwrap();
        limited.serve(&decoder).unwrap();
        sample_frame(&mut decoder, frugal::LOCATION, 40.0, soon(), || false);
        drop(decoder);
        assert!(limited.has_refused());
        assert_eq!(limited.bytes(), 100_000);
        assert_eq!(
            attempt(&source, &clip, 40.0, NETWORK_BYTES, Duration::ZERO),
            PosterSample::Unanswered
        );
        let late = Frugal::new(source.open_video().unwrap(), NETWORK_BYTES, Instant::now());
        let late = late.unwrap();
        let decoder = create_headless_decoder(true).unwrap();
        late.serve(&decoder).unwrap();
        decoder
            .load_with_file_options_sync(frugal::LOCATION, &[])
            .unwrap();
        wait_for_poster_frame(&decoder, soon());
        assert!(late.has_refused());
        assert_eq!(late.bytes(), 0);
    }

    #[test]
    fn a_video_without_a_usable_frame_is_told_from_one_that_is_gone() {
        let root = unique_temp_dir("okp-network-nothing");
        let path = root.path().join("broken.mkv");
        std::fs::write(&path, vec![7; 300_000]).unwrap();
        let broken = path.to_str().unwrap();
        for network in [true, false] {
            let source = LocalPoster::discover_on(broken, |_| network).unwrap();
            assert_eq!(
                attempt(&source, broken, 0.0, NETWORK_BYTES, PATIENCE),
                PosterSample::Nothing,
                "on a network volume: {network}"
            );
        }
        let gone = on_network(broken);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            attempt(&gone, broken, 0.0, NETWORK_BYTES, PATIENCE),
            PosterSample::Unanswered
        );
        assert_eq!(sample_history_poster(broken, 0.0), PosterSample::Unanswered);
    }

    #[test]
    fn markers_of_a_film_on_a_network_volume_are_not_read() {
        let root = unique_temp_dir("okp-network-marker");
        let clip = long_clip(root.path());
        assert!(decode_frame_at(&clip, 2.0).is_some());
        assert!(LocalPoster::discover_local_on(&clip, |_| true).is_none());
    }

    #[test]
    fn library_preview_samples_short_unplayed_clip_before_its_dark_tail() {
        assert_unplayed_clip_has_lit_preview(80);
        assert_unplayed_clip_has_lit_preview(20);
    }

    fn assert_unplayed_clip_has_lit_preview(frames: usize) {
        let root = unique_temp_dir("okp-catalog-poster");
        let path = root.path().join("clip.y4m");
        let mut bytes = b"YUV4MPEG2 W32 H18 F10:1 Ip A1:1 C420jpeg\n".to_vec();
        for frame in 0..frames {
            bytes.extend(b"FRAME\n");
            let middle = frames / 4..3 * frames / 4;
            let luma = if middle.contains(&frame) { 192 } else { 16 };
            bytes.extend([luma; 32 * 18]);
            bytes.extend([128; 32 * 18 / 2]);
        }
        std::fs::write(&path, bytes).unwrap();
        let image = decode_history_poster(path.to_str().unwrap(), 0.0)
            .expect("the catalog has no duration for a video before first playback");
        assert!(mean_bgra(&image, DEFAULT_STRIDE) > 100.0);
    }

    /// A phone video stored landscape and flagged for a 90° turn, like an iPhone portrait
    /// clip. Upright, its top is white and its bottom black.
    fn rotated_clip(root: &std::path::Path) -> String {
        let plain = root.join("plain.mp4");
        let rotated = root.join("rotated.mp4");
        // Stored 64×36: left half white, right half black.
        let encode = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("color=c=white:s=64x36:r=10:d=8,drawbox=x=32:y=0:w=32:h=36:color=black:t=fill")
            .args(["-pix_fmt", "yuv420p", "-c:v", "mpeg4", "-q:v", "2"])
            .arg(&plain)
            .status()
            .expect("ffmpeg is required for this test");
        assert!(encode.success());
        // Clockwise 90° display rotation, as ffprobe reports for a portrait iPhone clip.
        let flagged = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-display_rotation:v:0", "-90", "-i"])
            .arg(&plain)
            .args(["-c", "copy"])
            .arg(&rotated)
            .status()
            .expect("ffmpeg is required for this test");
        assert!(flagged.success());
        rotated.to_str().unwrap().to_owned()
    }

    fn assert_upright(image: &[u8], width: usize, height: usize) {
        assert_eq!(image.len(), width * height * 4);
        let band = |rows: std::ops::Range<usize>| {
            mean_bgra(
                &image[rows.start * width * 4..rows.end * width * 4],
                DEFAULT_STRIDE,
            )
        };
        let top = band(0..height / 4);
        let bottom = band(height - height / 4..height);
        assert!(
            top > 200.0 && bottom < 60.0,
            "upright picture: top {top}, bottom {bottom}"
        );
    }

    /// Before #995 the software renderer aborted the process in `mp_image_crop`.
    #[test]
    fn history_poster_turns_a_rotated_video_upright_instead_of_aborting() {
        let root = unique_temp_dir("okp-rotated-poster");
        let poster = decode_history_poster(&rotated_clip(root.path()), 8.0)
            .expect("a rotated video should still give a poster");
        assert_upright(&poster, POSTER_WIDTH, POSTER_HEIGHT);
    }

    #[test]
    fn marker_thumbnail_of_a_rotated_video_is_upright() {
        let root = unique_temp_dir("okp-rotated-marker");
        let marker =
            decode_frame_at(&rotated_clip(root.path()), 2.0).expect("a rotated marker thumbnail");
        assert_upright(&marker, MARKER_THUMB_WIDTH, MARKER_THUMB_HEIGHT);
    }

    #[test]
    fn upright_plan_covers_the_target_after_the_turn() {
        // A 4K iPhone frame turned a quarter: render 683×384 stored, 384×683 upright.
        let plan = UprightPlan::new(384, 216, Some((3840, 2160)), 90);
        assert_eq!(
            (plan.render_width, plan.render_height, plan.quarter_turns),
            (683, 384, 1)
        );
        // Landscape without rotation keeps the target aspect.
        let plan = UprightPlan::new(384, 216, Some((3840, 2160)), 0);
        assert_eq!(
            (plan.render_width, plan.render_height, plan.quarter_turns),
            (384, 216, 0)
        );
        // A wide film is rendered wider and cropped at the sides.
        let plan = UprightPlan::new(384, 216, Some((1482, 620)), 0);
        assert_eq!((plan.render_width, plan.render_height), (517, 216));
        assert_eq!(
            UprightPlan::new(384, 216, Some((3840, 2160)), -90).quarter_turns,
            3
        );
        assert_eq!(
            UprightPlan::new(384, 216, Some((3840, 2160)), 180).quarter_turns,
            2
        );
        // Unknown size: render the target directly, swapped when sideways.
        let plan = UprightPlan::new(160, 90, None, 270);
        assert_eq!((plan.render_width, plan.render_height), (90, 160));
        let plan = UprightPlan::new(160, 90, Some((1, 100_000)), 0);
        assert!(plan.render_width <= MAX_RENDER_SIDE && plan.render_height <= MAX_RENDER_SIDE);
    }

    #[test]
    fn upright_plan_turns_pixels_clockwise() {
        // Stored 3×2 frame, pixel value = index:  0 1 2 / 3 4 5.
        let stored: Vec<u8> = (0..6u8).flat_map(|v| [v, v, v, 0]).collect();
        let pixels = |plan: UprightPlan| -> Vec<u8> {
            plan.apply(&stored)
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[0])
                .collect()
        };
        let plan = |turns: usize, width: usize, height: usize| UprightPlan {
            width,
            height,
            quarter_turns: turns,
            render_width: 3,
            render_height: 2,
        };
        assert_eq!(pixels(plan(0, 3, 2)), [0, 1, 2, 3, 4, 5]);
        // Clockwise: the stored bottom-left becomes the upright top-left.
        assert_eq!(pixels(plan(1, 2, 3)), [3, 0, 4, 1, 5, 2]);
        assert_eq!(pixels(plan(2, 3, 2)), [5, 4, 3, 2, 1, 0]);
        assert_eq!(pixels(plan(3, 2, 3)), [2, 5, 1, 4, 0, 3]);
        // Centre crop of the upright 2×3 to 2×1 keeps the middle row.
        assert_eq!(pixels(plan(1, 2, 1)), [4, 1]);
    }
}
