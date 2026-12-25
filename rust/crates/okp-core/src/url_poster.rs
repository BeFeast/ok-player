//! Posters of online History entries.
//!
//! An online source has no local file to sample, so its History poster is either
//! the page thumbnail `yt-dlp` reported when it resolved the page, with a public
//! preview as a fallback for a verified YouTube video, or else a frame captured
//! while it played, picked by the score of local posters. All land in one cache, keyed by
//! [`crate::poster_frame::url_poster_cache_key`] of the original URL, as a JPEG
//! every shell can decode: `<cache dir>/`[`url_poster_relative_path`].
//!
//! Shells only look posters up there; the session fetches thumbnails and stores
//! frames. A poster goes with its History entry ([`remove_url_poster`]).

use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::image_luma::{DEFAULT_STRIDE, mean_bgra};
use crate::poster_frame::{
    POSTER_MIN_USABLE_LUMA, exact_url_poster_cache_key, url_poster_cache_key,
};
use crate::youtube_access::{self, YoutubeVideo};

/// Directory under the application cache directory that holds URL posters.
pub const URL_POSTER_DIR: &str = "continue-watching-posters";

/// Largest thumbnail body the session downloads.
pub const MAX_THUMBNAIL_BYTES: u64 = 4 * 1024 * 1024;

/// Bound on the whole thumbnail download.
pub const THUMBNAIL_TIMEOUT: Duration = Duration::from_secs(10);

/// Bounding box a stored poster is scaled down into.
pub const POSTER_MAX_SIZE: (u32, u32) = (640, 360);
/// Largest decoded image accepted, so a tiny file cannot expand into gigabytes.
const MAX_DECODED_PIXELS: u64 = 40_000_000;

/// The poster of `original_url`, relative to the application cache directory.
#[must_use]
pub fn url_poster_relative_path(original_url: &str) -> String {
    format!(
        "{URL_POSTER_DIR}/{}.jpg",
        url_poster_cache_key(original_url)
    )
}

/// The poster of `original_url` under `cache_dir`.
#[must_use]
pub fn url_poster_path(cache_dir: &Path, original_url: &str) -> PathBuf {
    cache_dir.join(url_poster_relative_path(original_url))
}

/// Only the strict public-page parser can authorize an alias or a preview.
/// The resolver's YouTube host hint alone also accepts arbitrary subdomains.
pub(crate) fn poster_video_id(url: &str) -> Option<String> {
    let video = YoutubeVideo::from_page(url, None, None)?;
    youtube_access::youtube_video_id(&video.page_url)
}

/// v2 filenames are one-way hashes. Probe the exact old link (including any
/// share parameters) and common plain spellings without enumerating History.
fn legacy_paths<'a>(original: &'a str, id: &'a str) -> impl Iterator<Item = String> + 'a {
    let prefix = original.strip_suffix(id);
    let path = |url: &str| format!("{URL_POSTER_DIR}/{}.jpg", exact_url_poster_cache_key(url));
    let exact = (prefix != Some("https://www.youtube.com/watch?v=")).then(|| path(original));
    let plain = [
        "https://youtu.be/",
        "https://youtube.com/watch?v=",
        "https://www.youtube.com/shorts/",
        "https://youtube.com/shorts/",
        "https://m.youtube.com/watch?v=",
        "https://music.youtube.com/watch?v=",
        "https://www.youtube.com/embed/",
        "https://www.youtube.com/live/",
        "https://www.youtube.com/v/",
        "https://www.youtube-nocookie.com/embed/",
    ]
    .into_iter()
    .filter(move |candidate| Some(*candidate) != prefix)
    .map(move |candidate| path(&format!("{candidate}{id}")));
    exact.into_iter().chain(plain)
}

/// Lookup only. Index zero is the shared destination. Stop at the first
/// decodable file or at `None`. Other sources have only their exact path.
#[must_use]
pub fn url_poster_relative_path_at(original_url: &str, index: u32) -> Option<String> {
    if index == 0 {
        return Some(url_poster_relative_path(original_url));
    }
    let id = poster_video_id(original_url)?;
    legacy_paths(original_url, &id).nth((index - 1) as usize)
}

/// The first usable cached poster of `original_url` in `poster_dir` (the
/// [`URL_POSTER_DIR`] under the application cache directory). Lookup only: it
/// reads app-owned JPEGs, follows the same alias chain as
/// [`url_poster_relative_path_at`] so a YouTube video saved under another link
/// is reused offline, and skips a broken, oversized or symlinked entry so a
/// later candidate (or the placeholder) shows instead of a corrupt picture.
#[must_use]
pub fn cached_url_poster(poster_dir: &Path, original_url: &str) -> Option<PathBuf> {
    let prefix = format!("{URL_POSTER_DIR}/");
    (0..)
        .map_while(|index| url_poster_relative_path_at(original_url, index))
        .filter_map(|relative| {
            let name = relative.strip_prefix(&prefix)?.to_owned();
            Some(poster_dir.join(name))
        })
        .find(|path| is_complete_jpeg_file(path))
}

/// A cheap check for projection, which may run on every History poll: a
/// regular file (never a link) within the size bound with JPEG start and end
/// markers. Playback recovery still decodes before reusing a file.
fn is_complete_jpeg_file(path: &Path) -> bool {
    use std::io::{Seek, SeekFrom};
    let Ok(metadata) = path.symlink_metadata() else {
        return false;
    };
    if !metadata.is_file() || !(4..=MAX_THUMBNAIL_BYTES).contains(&metadata.len()) {
        return false;
    }
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let Ok(mut file) = options.open(path) else {
        return false;
    };
    let (mut start, mut end) = ([0u8; 2], [0u8; 2]);
    file.read_exact(&mut start).is_ok()
        && file.seek(SeekFrom::End(-2)).is_ok()
        && file.read_exact(&mut end).is_ok()
        && start == [0xff, 0xd8]
        && end == [0xff, 0xd9]
}

/// The thumbnail address when the session may download it: an absolute
/// `http(s)` URL without whitespace or credentials.
#[must_use]
pub fn fetchable_thumbnail_url(url: &str) -> Option<&str> {
    let url = url.trim();
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || url.chars().any(char::is_whitespace) {
        return None;
    }
    Some(url)
}

pub(crate) fn fetch_image(url: &str, redirects: u32) -> io::Result<Vec<u8>> {
    fetch_image_with_timeout(url, redirects, THUMBNAIL_TIMEOUT)
}

fn fetch_image_with_timeout(url: &str, redirects: u32, timeout: Duration) -> io::Result<Vec<u8>> {
    let url = fetchable_thumbnail_url(url).ok_or_else(|| {
        io::Error::new(ErrorKind::InvalidInput, "thumbnail is not an http(s) URL")
    })?;
    let mut config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(5).min(timeout)))
        .max_redirects(redirects)
        .http_status_as_error(true);
    if is_loopback(url) {
        config = config.proxy(None);
    }
    let agent = ureq::Agent::new_with_config(config.build());
    let response = agent
        .get(url)
        .header("Accept", "image/jpeg,image/png,image/webp")
        .call()
        .map_err(|error| io::Error::other(error.to_string()))?;
    let mut body = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_THUMBNAIL_BYTES + 1)
        .read_to_end(&mut body)?;
    if body.len() as u64 > MAX_THUMBNAIL_BYTES {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "thumbnail is too large",
        ));
    }
    Ok(body)
}

fn is_loopback(url: &str) -> bool {
    let rest = url.split_once("://").map_or("", |(_, rest)| rest);
    ["127.0.0.1", "localhost", "[::1]"].iter().any(|host| {
        rest.strip_prefix(host)
            .is_some_and(|tail| tail.is_empty() || tail.starts_with([':', '/', '?', '#']))
    })
}

/// Decode a JPEG, PNG or WebP thumbnail and re-encode it as the JPEG poster of
/// `original_url` under `cache_dir`, scaled into 640×360. The file appears
/// atomically; on error nothing is written.
pub fn store_url_poster(
    image_bytes: &[u8],
    cache_dir: &Path,
    original_url: &str,
) -> io::Result<PathBuf> {
    let poster = encode_poster_jpeg(image_bytes)?;
    stage_poster(&poster, url_poster_path(cache_dir, original_url))?.publish()
}

/// The slow work is complete. The session can check privacy and publish with
/// one rename, or drop the temporary file without disturbing an existing JPEG.
pub struct PendingPoster {
    staged: tempfile::NamedTempFile,
    destination: PathBuf,
}

impl PendingPoster {
    pub fn publish(self) -> io::Result<PathBuf> {
        self.staged
            .persist(&self.destination)
            .map_err(|error| error.error)?;
        Ok(self.destination)
    }
}

fn stage_poster(poster: &[u8], destination: PathBuf) -> io::Result<PendingPoster> {
    let directory = destination
        .parent()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "poster has no directory"))?;
    std::fs::create_dir_all(directory)?;
    if !directory.symlink_metadata()?.is_dir() {
        return Err(io::Error::from(ErrorKind::NotADirectory));
    }
    let mut staged = tempfile::NamedTempFile::new_in(directory)?;
    staged.write_all(poster)?;
    staged.as_file().sync_all()?;
    Ok(PendingPoster {
        staged,
        destination,
    })
}

/// Only app-owned, complete JPEGs can suppress recovery or be reused verbatim.
fn read_cached_jpeg(path: &Path) -> Option<Vec<u8>> {
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_THUMBNAIL_BYTES {
        return None;
    }
    // The entry can change between the metadata check and opening the file.
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut bytes = Vec::new();
    options
        .open(path)
        .ok()?
        .take(MAX_THUMBNAIL_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_THUMBNAIL_BYTES
        || !bytes.starts_with(&[0xff, 0xd8])
        || !bytes.ends_with(&[0xff, 0xd9])
    {
        return None;
    }
    decode_image(&bytes).ok()?;
    Some(bytes)
}

/// An extractor may return a higher resolution rendition. Only use the public
/// image path for this ID, without a signed query or an unrelated redirect.
fn youtube_rendition<'a>(url: &'a str, id: &str) -> Option<&'a str> {
    let url = url.split(['?', '#']).next()?;
    let path = url.strip_prefix("https://i.ytimg.com/")?;
    let mut parts = path.split('/');
    let ("vi" | "vi_webp") = parts.next()? else {
        return None;
    };
    if parts.next()? != id {
        return None;
    }
    let name = parts.next()?;
    let (stem, "jpg" | "webp" | "png") = name.rsplit_once('.')? else {
        return None;
    };
    (parts.next().is_none()
        && !stem.is_empty()
        && stem
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')))
    .then_some(url)
}

/// Created only on playback. The worker retains hashed paths, never the page URL.
pub struct UrlPosterRequest {
    relative: String,
    legacy: Vec<String>,
    primary: Option<String>,
    preview: Option<String>,
}

impl UrlPosterRequest {
    #[must_use]
    pub fn new(original: &str, thumbnail: Option<&str>) -> Option<Self> {
        let id = poster_video_id(original);
        let preview = id.as_deref().and_then(youtube_access::preview_thumbnail);
        let primary = thumbnail
            .and_then(fetchable_thumbnail_url)
            .and_then(|url| match &id {
                Some(id) => youtube_rendition(url, id),
                None => Some(url),
            })
            .filter(|url| Some(*url) != preview.as_deref())
            .map(str::to_owned);
        if primary.is_none() && preview.is_none() {
            return None;
        }
        Some(Self {
            relative: url_poster_relative_path(original),
            legacy: id
                .map(|id| legacy_paths(original, &id).collect())
                .unwrap_or_default(),
            primary,
            preview,
        })
    }

    #[must_use]
    pub fn relative_path(&self) -> &str {
        &self.relative
    }

    /// Validate the cache off the session thread. At most two requests share
    /// one timeout, reserving half for a preview if the first URL stalls.
    pub fn prepare(&self, cache_dir: &Path, active: impl Fn() -> bool) -> Option<PendingPoster> {
        self.prepare_with(cache_dir, active, fetch_image_with_timeout)
    }

    fn prepare_with(
        &self,
        cache_dir: &Path,
        session_active: impl Fn() -> bool,
        mut fetch: impl FnMut(&str, u32, Duration) -> io::Result<Vec<u8>>,
    ) -> Option<PendingPoster> {
        let deadline = Instant::now() + THUMBNAIL_TIMEOUT;
        let active = || session_active() && Instant::now() < deadline;
        let destination = cache_dir.join(&self.relative);
        let stage = |bytes: &[u8]| {
            if !active() {
                return None;
            }
            stage_poster(bytes, destination.clone()).ok()
        };
        if !active() {
            return None;
        }
        if self.preview.is_some() {
            if let Ok(metadata) = destination.parent()?.symlink_metadata() {
                if !metadata.is_dir() || read_cached_jpeg(&destination).is_some() {
                    return None;
                }
                for relative in &self.legacy {
                    if !active() {
                        return None;
                    }
                    if let Some(bytes) = read_cached_jpeg(&cache_dir.join(relative)) {
                        return stage(&bytes);
                    }
                }
            }
        } else if read_cached_jpeg(&destination).is_some() {
            // A truncated or foreign file is missing artwork, not a cache hit:
            // retry the page thumbnail instead of keeping it forever.
            return None;
        }

        let redirects = if self.preview.is_some() { 0 } else { 3 };
        let mut sources = self.primary.iter().chain(&self.preview).peekable();
        while let Some(url) = sources.next() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let timeout = if sources.peek().is_some() {
                remaining / 2
            } else {
                remaining
            };
            if !active() || timeout.is_zero() {
                return None;
            }
            let Ok(bytes) = fetch(url, redirects, timeout) else {
                continue;
            };
            if !active() {
                return None;
            }
            if let Ok(jpeg) = encode_poster_jpeg(&bytes) {
                return stage(&jpeg);
            }
        }
        None
    }
}

pub(crate) fn decode_image(image_bytes: &[u8]) -> io::Result<image::DynamicImage> {
    let invalid = |message: String| io::Error::new(ErrorKind::InvalidData, message);
    let format = image::guess_format(image_bytes).map_err(|error| invalid(error.to_string()))?;
    if !matches!(
        format,
        image::ImageFormat::Jpeg | image::ImageFormat::Png | image::ImageFormat::WebP
    ) {
        return Err(invalid(format!("unsupported thumbnail format {format:?}")));
    }
    let mut reader = image::ImageReader::with_format(io::Cursor::new(image_bytes), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODED_PIXELS * 4);
    reader.limits(limits);
    let decoded = reader
        .decode()
        .map_err(|error| invalid(error.to_string()))?;
    if decoded.width() == 0 || decoded.height() == 0 {
        return Err(invalid("thumbnail has no pixels".to_owned()));
    }
    Ok(decoded)
}

/// The picture of the page `original` as a JPEG no larger than `max_size`. For a YouTube video
/// only its own pictures are asked for. Blocks for up to twice [`THUMBNAIL_TIMEOUT`].
pub(crate) fn fetch_page_picture(
    original: &str,
    thumbnail: Option<&str>,
    max_size: (u32, u32),
) -> Option<Vec<u8>> {
    let thumbnail = thumbnail.and_then(fetchable_thumbnail_url);
    let sources: Vec<(String, u32)> = match poster_video_id(original) {
        Some(id) => thumbnail
            .and_then(|url| youtube_rendition(url, &id))
            .map(str::to_owned)
            .into_iter()
            .chain([format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")])
            .map(|url| (url, 0))
            .collect(),
        None => thumbnail
            .map(|url| (url.to_owned(), 3))
            .into_iter()
            .collect(),
    };
    sources.into_iter().find_map(|(url, redirects)| {
        let image = decode_image(&fetch_image(&url, redirects).ok()?).ok()?;
        encode_jpeg(&scaled_into(image, max_size)).ok()
    })
}

pub(crate) fn encode_poster_jpeg(image_bytes: &[u8]) -> io::Result<Vec<u8>> {
    let invalid = |message: String| io::Error::new(ErrorKind::InvalidData, message);
    let decoded = decode_image(image_bytes)?;
    encode_jpeg(&scaled_into(decoded, POSTER_MAX_SIZE)).map_err(|error| invalid(error.to_string()))
}

fn scaled_into(image: image::DynamicImage, (width, height): (u32, u32)) -> image::RgbImage {
    if image.width() > width || image.height() > height {
        image.thumbnail(width, height).into_rgb8()
    } else {
        image.into_rgb8()
    }
}

fn encode_jpeg(rgb: &image::RgbImage) -> image::ImageResult<Vec<u8>> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85).encode_image(rgb)?;
    Ok(out)
}

fn mean_luma(rgb: &image::RgbImage) -> f64 {
    let bgra: Vec<u8> = rgb
        .pixels()
        .flat_map(|pixel| [pixel[2], pixel[1], pixel[0], 255])
        .collect();
    mean_bgra(&bgra, DEFAULT_STRIDE)
}

/// A captured frame, scored and ready to be stored as a poster.
pub struct PosterFrame {
    jpeg: Vec<u8>,
    pub luma: f64,
}

impl PosterFrame {
    /// Scale a `bgr0` frame with rows of `stride` bytes into `max_size`. Touches no file.
    pub fn from_bgr0(
        bgr0: &[u8],
        (width, height): (u32, u32),
        stride: usize,
        max_size: (u32, u32),
    ) -> io::Result<Self> {
        let invalid = || io::Error::new(ErrorKind::InvalidData, "the captured frame is incomplete");
        let row = width as usize * 4;
        if row == 0 || height == 0 || stride < row {
            return Err(invalid());
        }
        let rgb: Vec<u8> = bgr0
            .chunks(stride)
            .take(height as usize)
            .filter_map(|line| line.get(..row))
            .flat_map(|line| line.as_chunks::<4>().0)
            .flat_map(|pixel| [pixel[2], pixel[1], pixel[0]])
            .collect();
        let frame = image::RgbImage::from_raw(width, height, rgb).ok_or_else(invalid)?;
        let frame = scaled_into(frame.into(), max_size);
        Ok(Self {
            luma: mean_luma(&frame),
            jpeg: encode_jpeg(&frame).map_err(io::Error::other)?,
        })
    }

    /// Write the frame next to the poster of `original_url`, ready to be published.
    pub fn stage(&self, cache_dir: &Path, original_url: &str) -> io::Result<PendingPoster> {
        stage_poster(&self.jpeg, url_poster_path(cache_dir, original_url))
    }
}

/// Whether `original_url` has a poster worth keeping. A black one, as earlier versions stored
/// from the first frame, counts as missing.
#[must_use]
pub fn has_usable_poster(cache_dir: &Path, original_url: &str) -> bool {
    read_cached_jpeg(&url_poster_path(cache_dir, original_url))
        .and_then(|bytes| decode_image(&bytes).ok())
        .is_some_and(|image| mean_luma(&image.into_rgb8()) >= POSTER_MIN_USABLE_LUMA)
}

/// Delete the poster of `original_url` under every name it may have been stored.
pub fn remove_url_poster(cache_dir: &Path, original_url: &str) {
    if is_real_directory(&cache_dir.join(URL_POSTER_DIR)) {
        for relative in (0..).map_while(|index| url_poster_relative_path_at(original_url, index)) {
            let _ = std::fs::remove_file(cache_dir.join(relative));
        }
    }
}

/// Delete every URL poster, including those of entries that left History earlier. Other files
/// in the directory stay.
pub fn clear_url_posters(cache_dir: &Path) {
    let directory = cache_dir.join(URL_POSTER_DIR);
    if !is_real_directory(&directory) {
        return;
    }
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let is_poster = name
            .to_str()
            .and_then(|name| name.strip_prefix("url-")?.strip_suffix(".jpg"))
            .is_some_and(|key| key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit()));
        if is_poster {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn is_real_directory(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(format: image::ImageFormat, width: u32, height: u32) -> Vec<u8> {
        let picture = image::RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        let mut bytes = io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(picture)
            .write_to(&mut bytes, format)
            .expect("encode sample");
        bytes.into_inner()
    }

    #[test]
    fn poster_path_is_the_url_key_under_the_shared_poster_directory() {
        let url = "https://youtu.be/abc123";
        assert_eq!(
            url_poster_relative_path(url),
            format!(
                "continue-watching-posters/{}.jpg",
                url_poster_cache_key(url)
            )
        );
        assert_eq!(
            url_poster_path(Path::new("/cache/ok-player"), url),
            Path::new("/cache/ok-player").join(url_poster_relative_path(url))
        );
    }

    #[test]
    fn youtube_variants_reuse_one_stored_poster_including_the_old_watch_key() {
        let cache = tempfile::tempdir().unwrap();
        let stored = store_url_poster(
            &sample(image::ImageFormat::Png, 16, 9),
            cache.path(),
            "https://youtu.be/fixture0001?si=old#fragment",
        )
        .unwrap();
        // v2 hash of the plain www watch URL before URL aliases were supported.
        assert_eq!(
            stored.file_name().unwrap(),
            "url-7a4ae675f38983c3226411cc93ef7a7c8aa2672efad4ac1392a968a66ccbe012.jpg"
        );
        for variant in [
            "https://www.youtube.com/watch?v=fixture0001",
            "http://YouTube.com/watch?list=other&v=fixture0001#t=11",
            "https://music.youtube.com/watch?v=fixture0001&list=playlist",
            "https://youtu.be/fixture0001",
            "https://m.youtube.com/shorts/fixture0001?t=5",
            "https://youtube.com/live/fixture0001",
            "https://www.youtube.com/v/fixture0001",
            "https://www.youtube-nocookie.com/embed/fixture0001",
        ] {
            assert_eq!(url_poster_path(cache.path(), variant), stored, "{variant}");
        }
    }

    #[test]
    fn other_urls_keep_their_exact_identity() {
        assert_eq!(
            url_poster_cache_key("https://example.com/watch?v=fixture0001&t=12#chapter"),
            "url-101518d4c26e027bd08932259af2604d8fc1f43a3ba414a9b213373dbd2e0325"
        );
        let watch = url_poster_cache_key("https://www.youtube.com/watch?v=fixture0001");
        assert_ne!(
            url_poster_cache_key("https://www.youtube.com/watch?v=Fixture0001"),
            watch
        );
        for other in [
            "https://youtube.com.evil.test/watch?v=fixture0001",
            "https://other.youtube.com/watch?v=fixture0001",
            "https://user@youtube.com/watch?v=fixture0001",
            "https://youtube.com/watch?v=fixture0001&v=fixture0002",
            "https://youtu.be/fixture0001/extra",
            "https://youtube.com/playlist?list=fixture0001",
            "https://youtu.be/short",
            "file://youtube.com/watch?v=fixture0001",
        ] {
            assert_ne!(url_poster_cache_key(other), watch, "{other}");
            assert_ne!(
                url_poster_cache_key(other),
                url_poster_cache_key(&format!("{other}#chapter")),
                "{other}"
            );
            assert!(UrlPosterRequest::new(other, None).is_none(), "{other}");
        }
    }

    const WATCH: &str = "https://www.youtube.com/watch?v=fixture0001";
    const SHORTS: &str = "https://m.youtube.com/shorts/fixture0001?si=old#fragment";
    const PREVIEW: &str = "https://i.ytimg.com/vi/fixture0001/mqdefault.jpg";

    #[test]
    fn missing_artwork_repairs_a_broken_poster_and_replays_offline() {
        let cache = tempfile::tempdir().unwrap();
        let path = url_poster_path(cache.path(), WATCH);
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        let broken = b"\xff\xd8broken\xff\xd9";
        std::fs::write(&path, broken).unwrap();
        let pending = UrlPosterRequest::new(SHORTS, None)
            .unwrap()
            .prepare_with(
                cache.path(),
                || true,
                |url, redirects, timeout| {
                    assert_eq!(url, PREVIEW);
                    assert_eq!(redirects, 0);
                    assert!(timeout <= THUMBNAIL_TIMEOUT);
                    Ok(sample(image::ImageFormat::Png, 16, 9))
                },
            )
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), broken);
        assert_eq!(pending.publish().unwrap(), path);
        assert!(read_cached_jpeg(&path).is_some());
        let replay = UrlPosterRequest::new(WATCH, None).unwrap();
        assert!(
            replay
                .prepare_with(cache.path(), || true, |_, _, _| panic!("cache hit"))
                .is_none()
        );
    }

    #[test]
    fn extractor_gets_first_attempt_and_one_bounded_fallback_on_failure() {
        let primary = "https://i.ytimg.com/vi_webp/fixture0001/maxresdefault.webp";
        let request =
            UrlPosterRequest::new(WATCH, Some(&format!("{primary}?sig=ignored"))).unwrap();
        for failure in [None, Some(false), Some(true)] {
            let cache = tempfile::tempdir().unwrap();
            let mut calls = Vec::new();
            let pending = request
                .prepare_with(
                    cache.path(),
                    || true,
                    |url, redirects, timeout| {
                        assert_eq!(redirects, 0);
                        assert!(timeout <= THUMBNAIL_TIMEOUT);
                        calls.push(url.to_owned());
                        if calls.len() == 1 {
                            assert!(timeout <= THUMBNAIL_TIMEOUT / 2);
                            match failure {
                                Some(true) => return Err(io::ErrorKind::TimedOut.into()),
                                Some(false) => return Ok(b"not an image".to_vec()),
                                None => {}
                            }
                        }
                        Ok(sample(image::ImageFormat::WebP, 16, 9))
                    },
                )
                .unwrap();
            assert_eq!(
                pending.publish().unwrap(),
                url_poster_path(cache.path(), WATCH)
            );
            if failure.is_some() {
                assert_eq!(calls, [primary, PREVIEW]);
            } else {
                assert_eq!(calls, [primary]);
            }
        }
    }

    #[test]
    fn unrelated_or_duplicate_thumbnails_only_try_the_exact_preview_once_per_playback() {
        let cache = tempfile::tempdir().unwrap();
        for thumbnail in [
            PREVIEW,
            "https://i.ytimg.com/vi/fixture0001/mqdefault.jpg?cache=1",
            "https://i.ytimg.com/vi/fixture0002/hqdefault.jpg",
            "https://i.ytimg.com/vi/fixture0001/../fixture0002/hqdefault.jpg",
            "https://other.ytimg.com/vi/fixture0001/hqdefault.jpg",
            "https://user@i.ytimg.com/vi/fixture0001/hqdefault.jpg",
            "file:///cover.jpg",
        ] {
            let request = UrlPosterRequest::new(SHORTS, Some(thumbnail)).unwrap();
            let mut calls = 0;
            assert!(
                request
                    .prepare_with(
                        cache.path(),
                        || true,
                        |url, _, _| {
                            calls += 1;
                            assert_eq!(url, PREVIEW);
                            Err(io::ErrorKind::TimedOut.into())
                        }
                    )
                    .is_none()
            );
            assert_eq!(calls, 1);
            assert!(!cache.path().join(URL_POSTER_DIR).exists());
        }
    }

    #[test]
    fn a_plain_legacy_link_is_reused_from_a_different_spelling_without_downloading() {
        let cache = tempfile::tempdir().unwrap();
        let dir = cache.path().join(URL_POSTER_DIR);
        std::fs::create_dir(&dir).unwrap();
        let jpeg = sample(image::ImageFormat::Jpeg, 16, 9);
        let legacy =
            dir.join("url-e8a9966f1e0380a1dfb5e79288a1e26f4ec3333e379c9fb2ac5c6a5ec8f45f1c.jpg");
        std::fs::write(&legacy, &jpeg).unwrap();
        std::fs::write(url_poster_path(cache.path(), WATCH), b"broken").unwrap();
        let request = UrlPosterRequest::new(SHORTS, None).unwrap();
        let pending = request
            .prepare_with(cache.path(), || true, |_, _, _| panic!("legacy hit"))
            .unwrap();
        assert_eq!(std::fs::read(pending.publish().unwrap()).unwrap(), jpeg);
        assert_eq!(std::fs::read(legacy).unwrap(), jpeg);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_cannot_import_a_poster_from_another_profile() {
        let profiles = tempfile::tempdir().unwrap();
        let first = profiles.path().join("first");
        let second = profiles.path().join("second");
        let valid =
            store_url_poster(&sample(image::ImageFormat::Jpeg, 16, 9), &first, WATCH).unwrap();
        std::fs::create_dir_all(second.join(URL_POSTER_DIR)).unwrap();
        let legacy = second.join(url_poster_relative_path_at(SHORTS, 1).unwrap());
        std::os::unix::fs::symlink(&valid, legacy).unwrap();
        let request = UrlPosterRequest::new(SHORTS, None).unwrap();
        let mut attempts = 0;
        let pending = request.prepare_with(
            &second,
            || true,
            |_, _, _| {
                attempts += 1;
                Err(ErrorKind::TimedOut.into())
            },
        );
        assert_eq!(attempts, 1);
        assert!(pending.is_none());
        assert!(!url_poster_path(&second, WATCH).exists());
        assert!(valid.is_file());
    }

    #[test]
    fn private_during_a_request_stops_retries_and_publication() {
        let cache = tempfile::tempdir().unwrap();
        let active = std::cell::Cell::new(true);
        let primary = "https://i.ytimg.com/vi/fixture0001/hqdefault.jpg";
        let request = UrlPosterRequest::new(WATCH, Some(primary)).unwrap();
        for bytes in [vec![], sample(image::ImageFormat::Jpeg, 16, 9)] {
            active.set(true);
            assert!(
                request
                    .prepare_with(
                        cache.path(),
                        || active.get(),
                        |url, _, _| {
                            assert_eq!(url, primary);
                            active.set(false);
                            Ok(bytes.clone())
                        }
                    )
                    .is_none()
            );
            assert!(!active.get());
            assert!(!cache.path().join(URL_POSTER_DIR).exists());
        }
    }

    #[test]
    fn cached_lookup_reuses_another_link_of_the_same_video_offline() {
        let cache = tempfile::tempdir().unwrap();
        let dir = cache.path().join(URL_POSTER_DIR);
        assert_eq!(cached_url_poster(&dir, SHORTS), None);
        std::fs::create_dir(&dir).unwrap();
        let jpeg = sample(image::ImageFormat::Jpeg, 16, 9);
        // Saved under the v2 key of a plain youtu.be link before aliases existed.
        let legacy = cache
            .path()
            .join(url_poster_relative_path_at(SHORTS, 1).unwrap());
        std::fs::write(&legacy, &jpeg).unwrap();
        // The shared destination exists but is broken: it must not hide the alias.
        std::fs::write(url_poster_path(cache.path(), WATCH), b"<html>gone</html>").unwrap();
        assert_eq!(cached_url_poster(&dir, SHORTS), Some(legacy.clone()));
        // A healthy shared poster wins over every alias.
        let shared = store_url_poster(&jpeg, cache.path(), WATCH).unwrap();
        assert_eq!(cached_url_poster(&dir, SHORTS), Some(shared.clone()));
        assert_eq!(
            cached_url_poster(&dir, "https://youtu.be/fixture0001"),
            Some(shared)
        );
        // Other sites keep their exact identity and never borrow a YouTube poster.
        assert_eq!(
            cached_url_poster(&dir, "https://example.com/v/fixture0001"),
            None
        );
        assert!(legacy.is_file(), "lookup never deletes");
    }

    #[test]
    fn a_broken_poster_of_another_site_is_fetched_again() {
        let cache = tempfile::tempdir().unwrap();
        let page = "https://example.com/watch?id=7";
        let thumbnail = "https://example.com/thumb.png";
        let path = url_poster_path(cache.path(), page);
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"<html>error page</html>").unwrap();
        let request = UrlPosterRequest::new(page, Some(thumbnail)).unwrap();
        let mut calls = 0;
        let pending = request
            .prepare_with(
                cache.path(),
                || true,
                |url, redirects, _| {
                    calls += 1;
                    assert_eq!((url, redirects), (thumbnail, 3));
                    Ok(sample(image::ImageFormat::Png, 16, 9))
                },
            )
            .expect("a broken poster is missing artwork");
        assert_eq!(pending.publish().unwrap(), path);
        assert_eq!(calls, 1);
        assert_eq!(
            cached_url_poster(&cache.path().join(URL_POSTER_DIR), page),
            Some(path)
        );
        // Once healthy, the next playback is a cache hit without network work.
        assert!(
            request
                .prepare_with(cache.path(), || true, |_, _, _| panic!("cache hit"))
                .is_none()
        );
    }

    #[test]
    fn only_plain_http_thumbnails_are_fetchable() {
        assert_eq!(
            fetchable_thumbnail_url(" https://i.ytimg.com/vi/abc/maxresdefault.webp "),
            Some("https://i.ytimg.com/vi/abc/maxresdefault.webp")
        );
        assert!(fetchable_thumbnail_url("http://127.0.0.1:9/t.jpg").is_some());
        for refused in [
            "file:///etc/passwd",
            "data:image/png;base64,AAAA",
            "ftp://host/t.jpg",
            "https://user:pass@host/t.jpg",
            "https:///t.jpg",
            "https://host/a b.jpg",
        ] {
            assert_eq!(fetchable_thumbnail_url(refused), None, "{refused}");
        }
    }

    #[test]
    fn jpeg_png_and_webp_thumbnails_become_a_scaled_jpeg_poster() {
        let cache = tempfile::tempdir().expect("tempdir");
        for (index, format) in [
            image::ImageFormat::Jpeg,
            image::ImageFormat::Png,
            image::ImageFormat::WebP,
        ]
        .into_iter()
        .enumerate()
        {
            let url = format!("https://example.com/watch?v={index}");
            let stored =
                store_url_poster(&sample(format, 1280, 720), cache.path(), &url).expect("stored");
            assert_eq!(stored, url_poster_path(cache.path(), &url));
            let bytes = std::fs::read(&stored).expect("poster file");
            assert_eq!(
                image::guess_format(&bytes).ok(),
                Some(image::ImageFormat::Jpeg)
            );
            let poster = image::load_from_memory(&bytes).expect("decodes");
            assert_eq!((poster.width(), poster.height()), (640, 360), "{format:?}");
        }
    }

    #[test]
    fn a_padded_frame_keeps_its_colours_and_an_incomplete_one_is_refused() {
        // Two rows of 2 px (blue, red) with 4 bytes of white padding each.
        let row = [255, 0, 0, 0, 0, 0, 255, 0, 255, 255, 255, 255];
        let frame = PosterFrame::from_bgr0(&row.repeat(2), (2, 2), 12, (640, 360)).unwrap();
        // Only the first pixel is sampled in so small a frame: blue.
        assert!((frame.luma - 0.114 * 255.0).abs() < 0.1, "{}", frame.luma);
        // A blue frame stays blue all over: no red, and nothing of the white padding.
        let row = [[255, 0, 0, 0].repeat(16), vec![255; 8]].concat();
        let blue = PosterFrame::from_bgr0(&row.repeat(16), (16, 16), row.len(), (640, 360));
        let blue = decode_image(&blue.unwrap().jpeg).unwrap().into_rgb8();
        for pixel in blue.pixels() {
            assert!(
                pixel[2] > 240 && pixel[0] < 15 && pixel[1] < 15,
                "{pixel:?}"
            );
        }
        let row = [255, 0, 0, 0, 0, 0, 255, 0, 255, 255, 255, 255];
        for (bytes, size, stride) in [
            (row.to_vec(), (2, 2), 12),
            (row.repeat(2), (4, 2), 12),
            (Vec::new(), (0, 0), 0),
        ] {
            assert!(PosterFrame::from_bgr0(&bytes, size, stride, (640, 360)).is_err());
        }
        let large =
            PosterFrame::from_bgr0(&vec![200; 1280 * 720 * 4], (1280, 720), 5120, (640, 360));
        let stored = decode_image(&large.unwrap().jpeg).unwrap();
        assert_eq!((stored.width(), stored.height()), (640, 360));
    }

    #[test]
    fn removal_takes_every_name_of_one_video_and_clear_takes_only_url_posters() {
        let cache = tempfile::tempdir().unwrap();
        let jpeg = sample(image::ImageFormat::Jpeg, 16, 9);
        let shared = store_url_poster(&jpeg, cache.path(), WATCH).unwrap();
        let legacy = cache
            .path()
            .join(url_poster_relative_path_at(SHORTS, 1).unwrap());
        std::fs::write(&legacy, &jpeg).unwrap();
        let other = store_url_poster(&jpeg, cache.path(), "https://example.com/v").unwrap();
        let local = other.with_file_name("0123456789abcdef.p1600.jpg");
        std::fs::write(&local, &jpeg).unwrap();

        remove_url_poster(cache.path(), SHORTS);
        assert!(!shared.exists() && !legacy.exists());
        assert!(other.is_file());

        clear_url_posters(cache.path());
        assert!(!other.exists());
        assert!(local.is_file());
    }

    #[test]
    fn unreadable_thumbnail_writes_nothing() {
        let cache = tempfile::tempdir().expect("tempdir");
        let url = "https://example.com/watch?v=html";
        assert!(store_url_poster(b"<html>not an image</html>", cache.path(), url).is_err());
        assert!(store_url_poster(b"GIF89a\x01\x00\x01\x00", cache.path(), url).is_err());
        assert!(!url_poster_path(cache.path(), url).exists());
    }
}
