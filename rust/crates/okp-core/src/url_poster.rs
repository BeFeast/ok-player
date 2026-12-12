//! Posters of online History entries taken from the extractor's thumbnail.
//!
//! An online source has no local file to sample, so its History poster is either
//! a frame captured while it played (Linux) or the page thumbnail `yt-dlp`
//! reported when it resolved the page. Both land in one cache, keyed by
//! [`crate::poster_frame::url_poster_cache_key`] of the original URL, as a JPEG
//! every shell can decode: `<cache dir>/`[`url_poster_relative_path`].
//!
//! Shells only look posters up there; the session fetches thumbnails.

use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::poster_frame::url_poster_cache_key;

/// Directory under the application cache directory that holds URL posters.
pub const URL_POSTER_DIR: &str = "continue-watching-posters";

/// Largest thumbnail body the session downloads.
pub const MAX_THUMBNAIL_BYTES: u64 = 4 * 1024 * 1024;

/// Bound on the whole thumbnail download.
pub const THUMBNAIL_TIMEOUT: Duration = Duration::from_secs(10);

/// Bounding box a stored poster is scaled down into.
const POSTER_MAX_WIDTH: u32 = 640;
const POSTER_MAX_HEIGHT: u32 = 360;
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

/// Download a thumbnail with [`THUMBNAIL_TIMEOUT`] and [`MAX_THUMBNAIL_BYTES`].
pub fn fetch_thumbnail(url: &str) -> io::Result<Vec<u8>> {
    fetch_image(url, 3)
}

pub(crate) fn fetch_image(url: &str, redirects: u32) -> io::Result<Vec<u8>> {
    let url = fetchable_thumbnail_url(url).ok_or_else(|| {
        io::Error::new(ErrorKind::InvalidInput, "thumbnail is not an http(s) URL")
    })?;
    let mut config = ureq::Agent::config_builder()
        .timeout_global(Some(THUMBNAIL_TIMEOUT))
        .timeout_connect(Some(Duration::from_secs(5)))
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
    let destination = url_poster_path(cache_dir, original_url);
    let directory = destination
        .parent()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "poster has no directory"))?;
    std::fs::create_dir_all(directory)?;
    let mut staged = tempfile::NamedTempFile::new_in(directory)?;
    staged.write_all(&poster)?;
    staged.as_file().sync_all()?;
    staged.persist(&destination).map_err(|error| error.error)?;
    Ok(destination)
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

fn encode_poster_jpeg(image_bytes: &[u8]) -> io::Result<Vec<u8>> {
    let invalid = |message: String| io::Error::new(ErrorKind::InvalidData, message);
    let decoded = decode_image(image_bytes)?;
    let scaled = if decoded.width() > POSTER_MAX_WIDTH || decoded.height() > POSTER_MAX_HEIGHT {
        decoded.thumbnail(POSTER_MAX_WIDTH, POSTER_MAX_HEIGHT)
    } else {
        decoded
    };
    let rgb = scaled.to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
        .encode_image(&rgb)
        .map_err(|error| invalid(error.to_string()))?;
    Ok(out)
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
    fn unreadable_thumbnail_writes_nothing() {
        let cache = tempfile::tempdir().expect("tempdir");
        let url = "https://example.com/watch?v=html";
        assert!(store_url_poster(b"<html>not an image</html>", cache.path(), url).is_err());
        assert!(store_url_poster(b"GIF89a\x01\x00\x01\x00", cache.path(), url).is_err());
        assert!(!url_poster_path(cache.path(), url).exists());
    }
}
