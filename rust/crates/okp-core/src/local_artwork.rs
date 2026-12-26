//! Local poster lookup for an already selected media file. No directory
//! enumeration, tag-supplied paths, persistent state or writes. The caller
//! owns the profile and Private gate, and rechecks the key before caching.
use crate::media_formats;
use crate::poster_frame::{PosterSource, classify_source, poster_cache_key};
use crate::url_poster::MAX_THUMBNAIL_BYTES;
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

mod embedded;
#[cfg(test)]
mod tests;

pub const POSTER_WIDTH: usize = 384;
pub const POSTER_HEIGHT: usize = 216;
const MAX_SIDE: u32 = 4096;
const EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];

#[derive(Hash, PartialEq)]
struct Revision {
    size: u64,
    modified: std::time::Duration,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl Revision {
    fn from(meta: fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        if !meta.is_file() {
            return None;
        }
        // Opening a cloud placeholder can start a download.
        #[cfg(target_os = "macos")]
        {
            use std::os::macos::fs::MetadataExt as _;
            const SF_DATALESS: u32 = 0x4000_0000;
            if meta.st_flags() & SF_DATALESS != 0 {
                return None;
            }
        }
        Some(Self {
            size: meta.len(),
            modified: meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }

    /// What stays the same when a network volume is mounted again, which gives it another
    /// device number.
    fn lasting(&self) -> impl Hash + use<> {
        #[cfg(unix)]
        let identity = (self.identity.1, self.identity.2, self.identity.3);
        #[cfg(not(unix))]
        let identity = ();
        (self.size, self.modified, identity)
    }

    fn open(&self, path: &Path) -> Option<File> {
        let mut options = File::options();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            #[cfg(target_os = "macos")]
            let no_follow = libc::O_NOFOLLOW_ANY;
            #[cfg(not(target_os = "macos"))]
            let no_follow = libc::O_NOFOLLOW;
            options.custom_flags(no_follow | libc::O_NONBLOCK);
        }
        let file = options.open(path).ok()?;
        (Self::from(file.metadata().ok()?)? == *self).then_some(file)
    }
}

/// A cheap metadata snapshot. A cache hit never reads a picture or scans tags.
pub struct LocalPoster<'a> {
    path: &'a str,
    file: PathBuf,
    media: Revision,
    audio: bool,
    on_network: bool,
    sidecars: Vec<(PathBuf, Revision)>,
}

impl<'a> LocalPoster<'a> {
    pub fn discover(path: &'a str) -> Option<Self> {
        Self::discover_on(path, on_network)
    }

    /// [`Self::discover`] with another way to tell a network volume by the folder.
    pub fn discover_on(path: &'a str, on_network: impl Fn(&Path) -> bool) -> Option<Self> {
        Self::find(path, on_network, true)
    }

    /// [`Self::discover`] that refuses a network volume before it asks anything of it, for a
    /// caller that cannot wait for one.
    pub fn discover_local(path: &'a str) -> Option<Self> {
        Self::discover_local_on(path, on_network)
    }

    /// [`Self::discover_local`] with another way to tell a network volume by the folder.
    pub fn discover_local_on(path: &'a str, on_network: impl Fn(&Path) -> bool) -> Option<Self> {
        Self::find(path, on_network, false)
    }

    fn find(
        path: &'a str,
        on_network: impl Fn(&Path) -> bool,
        allow_network: bool,
    ) -> Option<Self> {
        let source = classify_source(path);
        let file = PathBuf::from(path);
        if source == PosterSource::Remote
            || path.starts_with("//")
            || !file.is_absolute()
            || file.components().any(|part| part == Component::ParentDir)
            || media_formats::is_hidden_file(&file)
            || media_formats::in_macos_package(&file)
            || !(media_formats::is_media(&file) || file.extension()?.eq_ignore_ascii_case("y4m"))
        {
            return None;
        }
        // Foundation's temporaryDirectory uses the system /var alias. Spell
        // out its real location so no-follow also applies to files there.
        #[cfg(target_os = "macos")]
        let file = match file.strip_prefix("/var/folders") {
            Ok(rest) => Path::new("/private/var/folders").join(rest),
            Err(_) => file,
        };
        let parent = file.parent()?;
        let audio = source == PosterSource::Audio;
        // Asked before anything on the volume is. The covers of music stay with local files.
        let on_network = on_network(parent);
        if (on_network && (audio || !allow_network)) || !real_directory(parent) {
            return None;
        }
        let media = Revision::from(file.symlink_metadata().ok()?)?;
        let stem = file.file_stem()?.to_str()?;
        let mut sidecars = Vec::new();
        let mut consider = |name: &str| {
            for ext in EXTENSIONS {
                let candidate = parent.join(format!("{name}.{ext}"));
                if let Some(revision) = candidate.symlink_metadata().ok().and_then(Revision::from)
                    && (1..=MAX_THUMBNAIL_BYTES).contains(&revision.size)
                    && !sidecars.iter().any(|(path, _)| path == &candidate)
                {
                    sidecars.push((candidate, revision));
                }
            }
        };
        if audio {
            // Same track and album conventions as the Windows and MPRIS resolvers.
            for name in [
                stem, "cover", "folder", "front", "poster", "album", "albumart",
            ] {
                consider(name);
            }
        } else {
            // A camera movie and a personal photo often have the same stem.
            // A loose poster in a shared folder must not label every video there.
            consider(&format!("{stem}-poster"));
            consider(&format!("{stem}.poster"));
            if parent
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(stem))
            {
                consider("poster");
                consider("cover");
                consider("folder");
            }
        }
        Some(Self {
            path,
            file,
            media,
            audio,
            on_network,
            sidecars,
        })
    }

    /// Whether the file is on a network volume, as only macOS tells: reading it takes the
    /// line from a film that plays, so a picture should ask for little.
    pub fn is_on_network(&self) -> bool {
        self.on_network
    }

    pub fn key(&self) -> String {
        if !self.audio && self.sidecars.is_empty() {
            // Also restores the original still when an override is removed.
            return poster_cache_key(
                self.path,
                self.media.size,
                self.media.modified.as_secs(),
                self.media.modified.subsec_nanos(),
            );
        }
        // A corrupt higher-priority cover may give way to any later candidate.
        // Include all revisions so either a repair or a replacement invalidates it.
        let mut hash = DefaultHasher::new();
        if self.on_network {
            let sidecars = self.sidecars.iter().map(|(path, it)| (path, it.lasting()));
            let sidecars = sidecars.collect::<Vec<_>>();
            ("network-art-v1", self.path, self.media.lasting(), sidecars).hash(&mut hash);
            return format!("{:016x}", hash.finish());
        }
        ("local-art-v1", self.path, &self.media, &self.sidecars).hash(&mut hash);
        format!("{:016x}", hash.finish())
    }

    /// Pin the verified file, even if its name is replaced while sampling.
    pub fn open_video(&self) -> Option<File> {
        if self.audio {
            return None;
        }
        self.media.open(&self.file)
    }

    /// An audio file can carry an embedded picture; a video only reuses a
    /// sidecar that belongs to it. Lets a shell skip work that cannot succeed.
    pub fn may_have_artwork(&self) -> bool {
        self.audio || !self.sidecars.is_empty()
    }

    /// Whether only artwork, never a sampled frame, can represent this file.
    pub fn is_audio(&self) -> bool {
        self.audio
    }

    /// [`Self::artwork`] as a JPEG for shells that keep posters as files in the
    /// application cache. Never written next to the media.
    pub fn artwork_jpeg(&self) -> Option<Vec<u8>> {
        let pixels = self.artwork()?;
        let mut rgb = Vec::with_capacity(POSTER_WIDTH * POSTER_HEIGHT * 3);
        for pixel in pixels.as_chunks::<4>().0 {
            rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
            .encode(
                &rgb,
                POSTER_WIDTH as u32,
                POSTER_HEIGHT as u32,
                image::ExtendedColorType::Rgb8,
            )
            .ok()?;
        Some(out)
    }

    /// Decode a cover into the same BGRx buffer as the software video renderer.
    /// No audio file is handed to a video decoder to hunt for a picture.
    pub fn artwork(&self) -> Option<Vec<u8>> {
        if self.audio
            && let Some(file) = self.media.open(&self.file)
            && let Some(bytes) = embedded::picture(file)
            && let Some(pixels) = decode(&bytes)
        {
            return Some(pixels);
        }
        self.sidecars.iter().find_map(|(path, revision)| {
            let file = revision.open(path)?;
            let mut bytes = Vec::with_capacity(revision.size as usize);
            file.take(revision.size + 1).read_to_end(&mut bytes).ok()?;
            (bytes.len() as u64 == revision.size).then(|| decode(&bytes))?
        })
    }
}

/// The part of a fitted poster that is the artwork: [`LocalPoster::artwork`] fits a square
/// cover or a portrait poster into 16:9 and leaves the rest of the frame black. Returns
/// `(x, y, width, height)` of what is not that black padding, or `None` for a frame with
/// nothing in it. `bgra` holds `width * height` pixels of four bytes, rows packed.
///
/// A shell that shows a song's cover in a square slot crops to this instead of showing the
/// bars, and a 16:9 frame without bars comes back whole.
pub fn fitted_art_bounds(
    bgra: &[u8],
    width: usize,
    height: usize,
) -> Option<(usize, usize, usize, usize)> {
    if width == 0 || height == 0 || bgra.len() < width * height * 4 {
        return None;
    }
    let lit = |x: usize, y: usize| {
        let at = (y * width + x) * 4;
        bgra[at] != 0 || bgra[at + 1] != 0 || bgra[at + 2] != 0
    };
    let column_lit = |x: usize| (0..height).any(|y| lit(x, y));
    let row_lit = |y: usize| (0..width).any(|x| lit(x, y));
    let left = (0..width).find(|&x| column_lit(x))?;
    let right = (0..width).rev().find(|&x| column_lit(x))?;
    let top = (0..height).find(|&y| row_lit(y))?;
    let bottom = (0..height).rev().find(|&y| row_lit(y))?;
    Some((left, top, right - left + 1, bottom - top + 1))
}

/// Extract raw embedded cover art bytes from a local audio file (ID3v2 APIC,
/// FLAC METADATA_BLOCK_PICTURE, or MP4/M4A covr) without invoking a decoder.
pub fn embedded_picture_bytes(path: &Path) -> Option<Vec<u8>> {
    if !path.is_absolute()
        || path.components().any(|part| part == Component::ParentDir)
        || media_formats::is_hidden_file(path)
        || media_formats::in_macos_package(path)
        || !media_formats::is_audio(path)
    {
        return None;
    }
    #[cfg(target_os = "macos")]
    let resolved = match path.strip_prefix("/var/folders") {
        Ok(rest) => Path::new("/private/var/folders").join(rest),
        Err(_) => path.to_path_buf(),
    };
    #[cfg(not(target_os = "macos"))]
    let resolved = path.to_path_buf();
    let parent = resolved.parent()?;
    if on_network(parent) || !real_directory(parent) {
        return None;
    }
    let meta = resolved.symlink_metadata().ok()?;
    let revision = Revision::from(meta)?;
    let file = revision.open(&resolved)?;
    embedded::picture(file)
}

fn on_network(folder: &Path) -> bool {
    #[cfg(target_os = "macos")]
    return !local_mount(folder);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = folder;
        false
    }
}

fn real_directory(parent: &Path) -> bool {
    #[cfg(test)]
    tests::LOOKS.with(|looks| looks.set(looks.get() + 1));
    // Check ancestors in order so an intermediate link cannot redirect even
    // the candidate metadata probes outside the selected folder.
    let mut part = PathBuf::new();
    parent.components().all(|name| {
        part.push(name);
        part.symlink_metadata().is_ok_and(|meta| meta.is_dir())
    })
}

#[cfg(target_os = "macos")]
fn local_mount(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    // Use the cached mount table before stat. A statfs of an offline SMB
    // path could itself talk to the server. Reject incomplete snapshots.
    let mut mounts = Vec::<libc::statfs>::with_capacity(128);
    let bytes = mounts.capacity() * std::mem::size_of::<libc::statfs>();
    // SAFETY: getfsstat writes at most 'bytes' to the allocated array. Expose
    // only the initialized prefix after checking the returned record count.
    unsafe {
        let n = libc::getfsstat(mounts.as_mut_ptr(), bytes as i32, libc::MNT_NOWAIT);
        if n <= 0 || n as usize >= mounts.capacity() {
            return false;
        }
        mounts.set_len(n as usize);
    }
    mounts.iter().all(|mount| {
        if mount.f_flags & libc::MNT_LOCAL as u32 != 0 {
            return true;
        }
        let name = mount.f_mntonname.map(|byte| byte as u8);
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        let root = Path::new(std::ffi::OsStr::from_bytes(&name[..end]));
        !on_mount(path, root)
    })
}

// The default macOS filesystem is case-insensitive. Match whole components
// so e.g. two similarly named volumes do not shadow one another.
#[cfg(any(target_os = "macos", test))]
fn on_mount(path: &Path, root: &Path) -> bool {
    let mut parts = path.iter();
    root.iter()
        .all(|name| parts.next().is_some_and(|p| p.eq_ignore_ascii_case(name)))
}

fn decode(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() as u64 > MAX_THUMBNAIL_BYTES {
        return None;
    }
    let format = image::guess_format(bytes).ok()?;
    if !matches!(
        format,
        image::ImageFormat::Jpeg | image::ImageFormat::Png | image::ImageFormat::WebP
    ) {
        return None;
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    if image.width() == 0 || image.height() == 0 {
        return None;
    }
    // Fit rather than cropping the title off a square album or a portrait poster.
    let art = image
        .thumbnail(POSTER_WIDTH as u32, POSTER_HEIGHT as u32)
        .to_rgba8();
    let left = (POSTER_WIDTH - art.width() as usize) / 2;
    let top = (POSTER_HEIGHT - art.height() as usize) / 2;
    let mut output = vec![0; POSTER_WIDTH * POSTER_HEIGHT * 4];
    for (x, y, pixel) in art.enumerate_pixels() {
        let index = ((top + y as usize) * POSTER_WIDTH + left + x as usize) * 4;
        let [r, g, b, a] = pixel.0;
        let opaque = |c: u8| (u16::from(c) * u16::from(a) / 255) as u8;
        output[index..index + 4].copy_from_slice(&[opaque(b), opaque(g), opaque(r), 255]);
    }
    Some(output)
}
