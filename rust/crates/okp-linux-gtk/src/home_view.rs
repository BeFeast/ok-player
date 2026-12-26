//! Home: what is loaded or worth going back to, what was played recently, and the
//! first-run start page.
//!
//! The media is the subject. The lead is one thing: the film or album loaded in this window,
//! else the most recent item that can be resumed. Its artwork is the band, not a card inside
//! it. Under it, what can be continued is shown with its picture and everything else as a
//! compact row, so an item without artwork costs a small glyph, not a poster-sized blank.
//! Opening a file or a link belongs to the top bar; Home repeats it only while it has
//! nothing else to show.

use super::*;
use okp_core::history_format::HistoryStateKind;
use okp_core::recents_shelf::HistoryItem;
use okp_core::shortcuts::ShortcutAction;

/// Items that can be resumed, shown with their pictures under the lead.
const HOME_CONTINUE_LIMIT: usize = 5;
/// Everything else, shown as compact rows.
const HOME_RECENT_LIMIT: usize = 6;
pub(crate) const MEDIA_THUMB_WIDTH: i32 = 96;
pub(crate) const MEDIA_THUMB_HEIGHT: i32 = 54;
const CONTINUE_CARD_WIDTH: i32 = 224;
const CONTINUE_CARD_HEIGHT: i32 = 126;

/// A title that may be a file name breaks between characters without a hyphen: an inserted
/// hyphen reads as part of the name ("Filenam-e").
pub(crate) fn break_without_hyphens(label: &gtk::Label) {
    let attributes = pango::AttrList::new();
    attributes.insert(pango::AttrInt::new_insert_hyphens(false));
    label.set_attributes(Some(&attributes));
}

/// A song's cover, without the black bars it was fitted into 16:9 with, or `None` when the
/// poster is a full frame (a film still, or a cover that already was 16:9).
fn fitted_cover(poster: &Path) -> Option<gdk::Texture> {
    let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_file(poster).ok()?;
    let (width, height) = (pixbuf.width() as usize, pixbuf.height() as usize);
    let channels = pixbuf.n_channels() as usize;
    let stride = pixbuf.rowstride() as usize;
    let bytes = pixbuf.read_pixel_bytes();
    if channels < 3 || bytes.len() < stride * height.saturating_sub(1) + width * channels {
        return None;
    }
    let mut packed = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let at = y * stride + x * channels;
            packed.extend_from_slice(&[bytes[at + 2], bytes[at + 1], bytes[at], 255]);
        }
    }
    let (x, y, art_width, art_height) =
        okp_core::local_artwork::fitted_art_bounds(&packed, width, height)?;
    if art_width * 100 >= width * 95 && art_height * 100 >= height * 95 {
        return None;
    }
    let cropped = pixbuf.new_subpixbuf(x as i32, y as i32, art_width as i32, art_height as i32);
    Some(gdk::Texture::for_pixbuf(&cropped))
}

/// The cover the lead shows for `poster`. The last one is kept, so that a refresh of Home
/// neither decodes the file again nor takes the same cover for a new one.
fn lead_cover(poster: &Path) -> Option<gdk::Texture> {
    type LastCover = (PathBuf, Option<std::time::SystemTime>, gdk::Texture);
    thread_local! {
        static LAST: RefCell<Option<LastCover>> = const { RefCell::new(None) };
    }
    let modified = crate::thumbnails::poster_modified(poster);
    LAST.with_borrow_mut(|last| {
        if let Some((path, when, texture)) = last
            && path == poster
            && *when == modified
        {
            return Some(texture.clone());
        }
        let texture = fitted_cover(poster).or_else(|| gdk::Texture::from_filename(poster).ok())?;
        *last = Some((poster.to_path_buf(), modified, texture.clone()));
        Some(texture)
    })
}

/// Decode and scale a thumbnail slot off the GTK main thread so view switches never block
/// the UI thread on disk I/O or image decoding.
fn decode_slot_rgba(
    path: &Path,
    width: i32,
    height: i32,
    audio: bool,
) -> Option<(Vec<u8>, i32, i32, bool)> {
    let img = image::open(path).ok()?;
    let target_w = (width.max(1) * 2) as u32;
    let target_h = (height.max(1) * 2) as u32;

    if audio {
        let rgba = img.to_rgba8();
        let (iw, ih) = (rgba.width() as usize, rgba.height() as usize);
        let mut bgra = Vec::with_capacity(iw * ih * 4);
        for px in rgba.pixels() {
            bgra.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
        if let Some((x, y, art_w, art_h)) =
            okp_core::local_artwork::fitted_art_bounds(&bgra, iw, ih)
            && !(art_w * 100 >= iw * 95 && art_h * 100 >= ih * 95)
        {
            let cropped = img.crop_imm(x as u32, y as u32, art_w as u32, art_h as u32);
            let side = target_h.max(64);
            let scaled = cropped.thumbnail(side, side).to_rgba8();
            let (sw, sh) = (scaled.width() as i32, scaled.height() as i32);
            return Some((scaled.into_raw(), sw, sh, true));
        }
    }

    let scaled = img.resize_to_fill(target_w, target_h, image::imageops::FilterType::Triangle);
    let rgba = scaled.to_rgba8();
    let (sw, sh) = (rgba.width() as i32, rgba.height() as i32);
    Some((rgba.into_raw(), sw, sh, false))
}

#[derive(Clone)]
struct CachedSlotTexture {
    texture: gdk::Texture,
    audio_cover: bool,
}

const SLOT_THUMB_CACHE_MAX: usize = 256;

/// A file, when it was written, the slot and whether it is a cover.
type SlotThumbKey = (PathBuf, Option<std::time::SystemTime>, i32, i32, bool);

struct ThumbDecodeJob {
    target_id: u64,
    key: SlotThumbKey,
}

struct ThumbDecodeResult {
    target_id: u64,
    key: SlotThumbKey,
    decoded: Option<(Vec<u8>, i32, i32, bool)>,
}

struct ThumbDecodeQueue {
    queue: std::sync::Mutex<std::collections::VecDeque<ThumbDecodeJob>>,
    wake: std::sync::Condvar,
    results: std::sync::Mutex<Vec<ThumbDecodeResult>>,
    drain_scheduled: std::sync::atomic::AtomicBool,
}

thread_local! {
    static SLOT_THUMB_CACHE: RefCell<(
        std::collections::HashMap<SlotThumbKey, CachedSlotTexture>,
        std::collections::VecDeque<SlotThumbKey>,
    )> = RefCell::new((
        std::collections::HashMap::new(),
        std::collections::VecDeque::new(),
    ));
    static SLOT_THUMB_TARGETS: RefCell<std::collections::HashMap<u64, glib::WeakRef<gtk::Box>>> =
        RefCell::new(std::collections::HashMap::new());
    static SLOT_THUMB_NEXT_ID: Cell<u64> = const { Cell::new(1) };
}

fn slot_thumb_cache_get(key: &SlotThumbKey) -> Option<CachedSlotTexture> {
    SLOT_THUMB_CACHE.with(|cell| cell.borrow().0.get(key).cloned())
}

fn slot_thumb_cache_put(key: SlotThumbKey, value: CachedSlotTexture) {
    SLOT_THUMB_CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        if !guard.0.contains_key(&key) {
            if guard.0.len() >= SLOT_THUMB_CACHE_MAX
                && let Some(oldest) = guard.1.pop_front()
            {
                guard.0.remove(&oldest);
            }
            guard.1.push_back(key.clone());
        }
        guard.0.insert(key, value);
    });
}

fn drain_decoded_thumbs() {
    let pool = thumb_decode_pool();
    pool.drain_scheduled
        .store(false, std::sync::atomic::Ordering::Release);
    let batch = {
        let mut guard = pool
            .results
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *guard)
    };
    for result in batch {
        let weak = SLOT_THUMB_TARGETS.with(|cell| cell.borrow_mut().remove(&result.target_id));
        let Some((rgba, sw, sh, audio_cover)) = result.decoded else {
            continue;
        };
        if sw <= 0 || sh <= 0 {
            continue;
        }
        let bytes = glib::Bytes::from_owned(rgba);
        let texture: gdk::Texture = gdk::MemoryTexture::new(
            sw,
            sh,
            gdk::MemoryFormat::R8g8b8a8,
            &bytes,
            (sw as usize) * 4,
        )
        .upcast();
        let cached = CachedSlotTexture {
            texture,
            audio_cover,
        };
        let height = result.key.3;
        slot_thumb_cache_put(result.key, cached.clone());
        if let Some(slot) = weak.and_then(|w| w.upgrade()) {
            while let Some(child) = slot.first_child() {
                slot.remove(&child);
            }
            let widget = build_slot_picture_widget(&cached, height);
            widget.set_hexpand(true);
            widget.set_vexpand(true);
            slot.append(&widget);
        }
    }
    // Prune dead weak refs if the map ever grew large across page rebuilds.
    SLOT_THUMB_TARGETS.with(|cell| {
        let mut map = cell.borrow_mut();
        if map.len() > 256 {
            map.retain(|_, w| w.upgrade().is_some());
        }
    });
}

fn thumb_decode_pool() -> &'static ThumbDecodeQueue {
    static POOL: std::sync::OnceLock<ThumbDecodeQueue> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let pool = ThumbDecodeQueue {
            queue: std::sync::Mutex::new(std::collections::VecDeque::new()),
            wake: std::sync::Condvar::new(),
            results: std::sync::Mutex::new(Vec::new()),
            drain_scheduled: std::sync::atomic::AtomicBool::new(false),
        };
        // Leak-free static pointer access via OnceLock after initialization: spawn workers
        // lazily on first enqueue below.
        pool
    })
}

fn ensure_thumb_workers_started() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        for idx in 0..2 {
            let _ = std::thread::Builder::new()
                .name(format!("okp-thumb-decode-{idx}"))
                .spawn(move || {
                    let pool = thumb_decode_pool();
                    loop {
                        let job = {
                            let mut guard = pool
                                .queue
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            loop {
                                if let Some(job) = guard.pop_front() {
                                    break job;
                                }
                                guard = pool
                                    .wake
                                    .wait(guard)
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                            }
                        };
                        let decoded = decode_slot_rgba(&job.key.0, job.key.2, job.key.3, job.key.4);
                        {
                            let mut out = pool
                                .results
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            out.push(ThumbDecodeResult {
                                target_id: job.target_id,
                                key: job.key,
                                decoded,
                            });
                        }
                        if !pool
                            .drain_scheduled
                            .swap(true, std::sync::atomic::Ordering::AcqRel)
                        {
                            glib::MainContext::default().invoke(drain_decoded_thumbs);
                        }
                    }
                });
        }
    });
}

fn build_slot_picture_widget(cached: &CachedSlotTexture, height: i32) -> gtk::Widget {
    if cached.audio_cover {
        let frame = gtk::Overlay::new();
        frame.add_css_class("okp-media-thumb-cover-frame");
        frame.set_overflow(gtk::Overflow::Hidden);
        let wash = gtk::Picture::for_paintable(&cached.texture);
        wash.add_css_class("okp-media-thumb-wash");
        wash.set_can_shrink(true);
        wash.set_content_fit(gtk::ContentFit::Cover);
        frame.set_child(Some(&wash));
        let sharp = gtk::Picture::for_paintable(&cached.texture);
        sharp.add_css_class("okp-media-thumb-cover");
        sharp.set_can_shrink(true);
        sharp.set_content_fit(gtk::ContentFit::Contain);
        sharp.set_size_request(height, height);
        sharp.set_halign(gtk::Align::Center);
        frame.add_overlay(&sharp);
        frame.set_measure_overlay(&sharp, false);
        return frame.upcast();
    }
    let picture = gtk::Picture::for_paintable(&cached.texture);
    picture.set_can_shrink(true);
    picture.set_content_fit(gtk::ContentFit::Cover);
    picture.upcast()
}

/// The picture of a history item for a `width` x `height` slot. Decoded off the GTK main
/// thread at twice the slot (a 2x panel) and cached in memory so view switches never block
/// the UI thread.
pub(crate) fn slot_picture(item_path: &str, poster: &Path, width: i32, height: i32) -> gtk::Widget {
    let audio = okp_core::poster_frame::classify_source(item_path)
        == okp_core::poster_frame::PosterSource::Audio;
    let modified = crate::thumbnails::poster_modified(poster);
    let key = (poster.to_path_buf(), modified, width, height, audio);
    if let Some(cached) = slot_thumb_cache_get(&key) {
        return build_slot_picture_widget(&cached, height);
    }

    let slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    slot.set_hexpand(true);
    slot.set_vexpand(true);
    let target_id = SLOT_THUMB_NEXT_ID.with(|cell| {
        let id = cell.get();
        cell.set(id.wrapping_add(1).max(1));
        id
    });
    SLOT_THUMB_TARGETS.with(|cell| {
        cell.borrow_mut().insert(target_id, slot.downgrade());
    });
    ensure_thumb_workers_started();
    let pool = thumb_decode_pool();
    {
        let mut queue = pool
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if queue.len() < 512 {
            queue.push_back(ThumbDecodeJob { target_id, key });
            pool.wake.notify_one();
        }
    }
    slot.upcast()
}

/// The 16:9 picture of a history item, or an honest small glyph where there is none: a
/// film strip, a note, or a warning for media that is gone.
pub(crate) fn media_thumb(
    item: &HistoryItem,
    available: bool,
    width: i32,
    height: i32,
) -> gtk::Overlay {
    let frame = gtk::Overlay::new();
    frame.add_css_class("okp-media-thumb");
    frame.set_overflow(gtk::Overflow::Hidden);
    frame.set_size_request(width, height);
    frame.set_halign(gtk::Align::Start);
    frame.set_valign(gtk::Align::Center);
    frame.set_hexpand(false);
    frame.set_vexpand(false);

    let is_audio = okp_core::poster_frame::classify_source(&item.path)
        == okp_core::poster_frame::PosterSource::Audio;
    let glyph = gtk::Image::from_icon_name(if !available {
        "okp-dialog-warning-symbolic"
    } else if is_audio {
        "okp-audio-x-generic-symbolic"
    } else {
        "okp-video-x-generic-symbolic"
    });
    glyph.add_css_class("okp-media-thumb-glyph");
    glyph.set_pixel_size((height / 3).clamp(16, 30));
    glyph.set_halign(gtk::Align::Center);
    glyph.set_valign(gtk::Align::Center);
    frame.set_child(Some(&glyph));

    let poster = item
        .poster_path
        .as_deref()
        .map(Path::new)
        .filter(|path| available && path.is_file());
    if let Some(path) = poster {
        let picture = slot_picture(&item.path, path, width, height);
        picture.add_css_class("okp-media-thumb-picture");
        frame.add_overlay(&picture);
        frame.set_measure_overlay(&picture, false);
        frame.add_css_class("has-art");
    } else {
        frame.add_css_class(if !available {
            "is-missing"
        } else if is_audio {
            "is-audio"
        } else {
            "is-video"
        });
    }
    if available
        && item.state_kind == HistoryStateKind::Progress
        && (0.01..0.96).contains(&item.progress)
    {
        let progress = gtk::ProgressBar::new();
        progress.add_css_class("okp-media-thumb-progress");
        progress.set_fraction(item.progress);
        progress.set_valign(gtk::Align::End);
        progress.set_halign(gtk::Align::Fill);
        frame.add_overlay(&progress);
        frame.set_measure_overlay(&progress, false);
    }
    frame
}

/// How far along an item is, in the words every surface uses for it.
pub(crate) fn media_state_text(item: &HistoryItem, available: bool) -> String {
    if !available {
        return "Missing".to_owned();
    }
    match item.state_kind {
        HistoryStateKind::Finished => "Finished".to_owned(),
        HistoryStateKind::Barely => String::new(),
        HistoryStateKind::Progress => {
            let label = item.state_label.trim();
            // "0%" and "1m in · 0%" are what a finished or unmeasured item is filed as.
            if label.eq_ignore_ascii_case("duration unknown")
                || label == "0%"
                || label.ends_with("· 0%")
            {
                String::new()
            } else {
                label.to_owned()
            }
        }
    }
}

/// The key of the source the window is playing, for telling the lead apart from history.
pub(crate) fn active_source_key(state: &PlayerState) -> Option<String> {
    state
        .current_file
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned())
        .or_else(|| state.current_url.clone())
}

fn is_active_item(item: &HistoryItem, state: &PlayerState) -> bool {
    item.source()
        .is_current(state.current_file.as_deref(), state.current_url.as_deref())
}

/// What the lead shows beside or behind its text.
#[derive(Clone, PartialEq)]
pub(crate) enum LeadArt {
    /// A still of the film, and when it was written: it fills the band.
    Poster(PathBuf, Option<std::time::SystemTime>),
    /// A backdrop the media server composed for a wide crop: it fills the band too.
    Backdrop(gdk::Texture),
    /// An album cover: a square card beside the text, its colours washed behind it.
    Cover(gdk::Texture),
    /// An album whose files carry no picture: the generated sleeve every music surface uses.
    Sleeve {
        album: String,
        artist: Option<String>,
    },
    /// Nothing to show: a glyph for the kind of media.
    Glyph { audio: bool },
}

/// What the lead's button does.
#[derive(Clone, PartialEq)]
pub(crate) enum LeadAction {
    /// Load the item from history.
    Play(PlaylistItem),
    /// The film is loaded in this window: show it where it is.
    ReturnToVideo,
    /// The album is loaded or parked: open Now Playing.
    OpenNowPlaying,
    /// A film of the connected Jellyfin library, from where it stopped.
    Jellyfin { id: String, position: f64 },
}

/// The one thing Home leads with.
#[derive(Clone)]
pub(crate) struct LeadModel {
    pub(crate) eyebrow: &'static str,
    /// The media is loaded in this window right now.
    pub(crate) live: bool,
    pub(crate) title: String,
    pub(crate) meta: String,
    pub(crate) state_text: String,
    pub(crate) progress: Option<f64>,
    pub(crate) art: LeadArt,
    pub(crate) action: LeadAction,
    pub(crate) button: &'static str,
    /// The history entry behind it, for "Show in History" and "Remove from history".
    pub(crate) history: Option<HistoryItem>,
}

impl LeadModel {
    /// Whether a lead built from `other` would look and act like this one. The position of a
    /// loaded film moves on in its history entry, but the lead does not show it.
    fn shows_the_same(&self, other: &Self) -> bool {
        let entry = |lead: &Self| {
            lead.history
                .as_ref()
                .map(|item| (item.path.clone(), item.title.clone()))
        };
        self.eyebrow == other.eyebrow
            && self.live == other.live
            && self.title == other.title
            && self.meta == other.meta
            && self.state_text == other.state_text
            && self.progress == other.progress
            && self.art == other.art
            && self.action == other.action
            && self.button == other.button
            && entry(self) == entry(other)
    }

    /// The most recent item that can be resumed, or the film loaded in this window when
    /// `active` says the item is that film.
    pub(crate) fn from_history(item: &HistoryItem, active: bool) -> Self {
        let is_audio = okp_core::poster_frame::classify_source(&item.path)
            == okp_core::poster_frame::PosterSource::Audio;
        let poster = item
            .poster_path
            .as_deref()
            .map(PathBuf::from)
            .filter(|path| path.is_file());
        let art = match poster {
            // The cover itself, not the 16:9 poster it was fitted into.
            Some(path) if is_audio => lead_cover(&path)
                .map(LeadArt::Cover)
                .unwrap_or(LeadArt::Glyph { audio: true }),
            Some(path) => LeadArt::Poster(path, item.poster_modified),
            None => LeadArt::Glyph { audio: is_audio },
        };
        let source_label = humanize_location(&item.path, &item.location);
        let meta = if item.duration.is_finite() && item.duration > 0.0 {
            format!(
                "{source_label}  ·  {}",
                okp_core::recents_shelf::runtime_label(item.duration)
            )
        } else {
            source_label
        };
        // A loaded film moves on while Home is shown: its position belongs to the chip in
        // the bar, which follows it, not to a label that would go stale.
        let resumable = !active
            && item.state_kind == HistoryStateKind::Progress
            && (0.01..0.96).contains(&item.progress);
        Self {
            eyebrow: if active {
                "Now playing"
            } else {
                match (item.state_kind, is_audio) {
                    (HistoryStateKind::Progress, true) => "Continue listening",
                    (HistoryStateKind::Progress, false) => "Continue watching",
                    _ => "Recently played",
                }
            },
            live: active,
            title: item.title.clone(),
            meta,
            state_text: if active {
                String::new()
            } else {
                media_state_text(item, true)
            },
            progress: resumable.then_some(item.progress),
            art,
            action: if active {
                LeadAction::ReturnToVideo
            } else {
                LeadAction::Play(item.source())
            },
            button: if active {
                "Return to video"
            } else {
                home_hero_action_label(item.state_kind)
            },
            history: Some(item.clone()),
        }
    }

    /// The album that is loaded or parked, as Music names it.
    pub(crate) fn from_album(chip: &crate::music_view::MusicChip) -> Self {
        let meta = [chip.artist.as_str(), chip.album.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("  ·  ");
        let art = match &chip.texture {
            Some(texture) => LeadArt::Cover(texture.clone()),
            None if !chip.album.is_empty() => LeadArt::Sleeve {
                album: chip.album.clone(),
                artist: (!chip.artist.is_empty()).then(|| chip.artist.clone()),
            },
            None => LeadArt::Glyph { audio: true },
        };
        Self {
            eyebrow: "Now playing",
            live: true,
            title: chip.title.clone(),
            meta,
            state_text: String::new(),
            progress: None,
            art,
            action: LeadAction::OpenNowPlaying,
            button: "Open Now Playing",
            history: None,
        }
    }

    /// A film of the connected library to continue, or the first one there is, shown on
    /// its server backdrop on a Home that has no history of its own.
    pub(crate) fn from_jellyfin(
        movie: &crate::jellyfin_view::HomeMovieItem,
        backdrop: gdk::Texture,
    ) -> Self {
        let progress = match (movie.position, movie.duration) {
            (Some(position), Some(duration)) if duration > 0.0 && position > 1.0 => {
                Some(position / duration).filter(|fraction| (0.01..0.96).contains(fraction))
            }
            _ => None,
        };
        let mut meta = vec!["Jellyfin".to_owned()];
        meta.extend(movie.year.map(|year| year.to_string()));
        meta.extend(
            movie
                .duration
                .filter(|duration| *duration > 0.0)
                .map(okp_core::recents_shelf::runtime_label),
        );
        let state_text = match (progress, movie.position, movie.duration) {
            (Some(_), Some(position), Some(duration)) => {
                let left = ((duration - position) / 60.0).ceil().max(1.0) as u64;
                if left >= 60 {
                    format!("{}h {}m left", left / 60, left % 60)
                } else {
                    format!("{left}m left")
                }
            }
            _ => String::new(),
        };
        Self {
            eyebrow: if progress.is_some() {
                "Continue watching"
            } else {
                "From your library"
            },
            live: false,
            title: movie.title.clone(),
            meta: meta.join("  ·  "),
            state_text,
            progress,
            art: LeadArt::Backdrop(backdrop),
            action: LeadAction::Jellyfin {
                id: movie.id.clone(),
                position: progress.and(movie.position).unwrap_or(0.0),
            },
            button: if progress.is_some() { "Resume" } else { "Play" },
            history: None,
        }
    }

    /// A film loaded in this window that history does not list: a private session, or an
    /// item opened a moment ago.
    pub(crate) fn from_loaded_video(title: String, source: &str) -> Self {
        Self {
            eyebrow: "Now playing",
            live: true,
            title,
            meta: humanize_location(source, ""),
            state_text: String::new(),
            progress: None,
            art: LeadArt::Glyph { audio: false },
            action: LeadAction::ReturnToVideo,
            button: "Return to video",
            history: None,
        }
    }
}

/// Whether the viewer is pressing something in `widget`, with the pointer or a key, or has a menu of
/// it open. A button that is taken away then loses the click, or gives it to what is under the menu,
/// and the viewer pressed what they saw.
pub(crate) fn is_pressed(widget: &impl IsA<gtk::Widget>) -> bool {
    let widget = widget.upcast_ref::<gtk::Widget>();
    widget.state_flags().contains(gtk::StateFlags::ACTIVE)
        || widget.has_css_class("keyboard-activating")
        || widget
            .downcast_ref::<gtk::MenuButton>()
            .and_then(gtk::MenuButton::popover)
            .is_some_and(|menu| menu.is_visible())
        || std::iter::successors(widget.first_child(), gtk::Widget::next_sibling)
            .any(|child| is_pressed(&child))
}

/// The media loaded in this window, as a lead, and the history item it is when it has one.
///
/// Loaded media leads Home whether or not history lists it: a private session and an empty
/// history still have something playing, and the page must not act as if they had not.
fn loaded_lead(
    surface: &EmptySurface,
    state: &PlayerState,
    items: &[HistoryItem],
) -> Option<(LeadModel, Option<usize>)> {
    let active = items.iter().position(|item| is_active_item(item, state));
    if surface.music_present.get()
        && let Some(chip) = surface.music.chip()
    {
        return Some((LeadModel::from_album(&chip), active));
    }
    if !surface.has_active_media.get() {
        return None;
    }
    if let Some(index) = active {
        return Some((LeadModel::from_history(&items[index], true), active));
    }
    let item = state
        .current_file
        .clone()
        .map(PlaylistItem::Local)
        .or_else(|| state.current_url.clone().map(PlaylistItem::Url))?;
    let title = state.playlist.entry_title(&item).unwrap_or_else(|| {
        okp_core::shell_layout::presentation_title(&item.display_name()).to_owned()
    });
    let source = active_source_key(state).unwrap_or_default();
    Some((LeadModel::from_loaded_video(title, &source), None))
}

/// What identifies the lead Home would build now, so the page is rebuilt when it changes.
pub(crate) fn loaded_lead_key(surface: &EmptySurface, state: &PlayerState) -> Option<String> {
    if surface.music_present.get()
        && let Some(chip) = surface.music.chip()
    {
        return Some(format!("music:{}:{}", chip.key, chip.title));
    }
    surface
        .has_active_media
        .get()
        .then(|| active_source_key(state))
        .flatten()
}

fn page_width(parent: &gtk::ApplicationWindow) -> i32 {
    if parent.width() > 0 {
        parent.width()
    } else {
        parent.default_width()
    }
}

/// Whether Home is one column in a window `width` wide.
pub(crate) fn home_is_narrow(width: i32) -> bool {
    width < okp_core::shell_layout::HOME_NARROW_WIDTH
}

fn section_heading(title: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.add_css_class("okp-home-section-heading");
    let heading = gtk::Label::new(Some(title));
    heading.add_css_class("okp-home-section-title");
    heading.set_xalign(0.0);
    heading.set_hexpand(true);
    row.append(&heading);
    row
}

/// A FlowBox whose children are buttons: focus and activation stay with the buttons.
///
/// Homogeneous, because of what a FlowBox asks for otherwise: with a minimum of one child per
/// line its natural width is one child. Aligned to the start it then gets that width and
/// stacks its children, while its parent has kept the height of the full width (#1624).
fn button_flow(class: &str, max: u32) -> gtk::FlowBox {
    let flow = gtk::FlowBox::new();
    flow.add_css_class(class);
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_homogeneous(true);
    flow.set_min_children_per_line(1);
    flow.set_max_children_per_line(max);
    flow.set_valign(gtk::Align::Start);
    flow
}

fn release_flow_focus(flow: &gtk::FlowBox) {
    let mut child = flow.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        widget.set_focusable(false);
    }
}

/// Home with something to go back to: the lead, what can be continued, the recent rows,
/// and the Jellyfin rail.
///
/// The page stays while its content changes. A playing video files its position every few
/// seconds, and a page built anew each time starts at its top, without the keyboard focus and
/// with other widgets under the pointer (#1531).
pub(crate) struct HomePage {
    content: gtk::Box,
    narrow: bool,
    lead: RefCell<Option<(LeadModel, gtk::Overlay)>>,
    to_continue: HomeShelf,
    recent: HomeShelf,
    see_all: gtk::Button,
    movies: gtk::Box,
    /// The place on screen is already being held for the next layout.
    holding: Rc<Cell<bool>>,
}

/// One group of history items on Home, in the order they are shown.
struct HomeShelf {
    section: gtk::Box,
    heading: gtk::Box,
    flow: gtk::FlowBox,
    /// Pictures side by side instead of compact rows.
    pictures: bool,
    cards: RefCell<Vec<(HistoryItem, gtk::Overlay)>>,
}

impl HomeShelf {
    fn new(title: &str, flow: gtk::FlowBox, pictures: bool) -> Self {
        let section = gtk::Box::new(gtk::Orientation::Vertical, 10);
        section.add_css_class("okp-home-section");
        let heading = section_heading(title);
        section.append(&heading);
        section.append(&flow);
        Self {
            section,
            heading,
            flow,
            pictures,
            cards: RefCell::default(),
        }
    }

    fn card(&self, path: &str) -> Option<gtk::Overlay> {
        self.cards
            .borrow()
            .iter()
            .find(|(item, _)| item.path == path)
            .map(|(_, card)| card.clone())
    }

    /// The item whose card satisfies `test`.
    fn path_where(&self, test: impl Fn(&gtk::Overlay) -> bool) -> Option<String> {
        self.cards
            .borrow()
            .iter()
            .find(|(_, card)| test(card))
            .map(|(item, _)| item.path.clone())
    }

    /// Show `items`. The card of an item that stays is the same widget, with new content only
    /// when the item changed.
    fn update(&self, items: &[&HistoryItem], build: impl Fn(&HistoryItem) -> gtk::Overlay) {
        let mut cards = self.cards.borrow_mut();
        cards.retain(|(old, card)| {
            let stays = items.iter().any(|item| item.path == old.path);
            if !stays && let Some(slot) = card.parent() {
                self.flow.remove(&slot);
            }
            stays
        });
        for (index, item) in items.iter().enumerate() {
            let at = cards.iter().position(|(old, _)| old.path == item.path);
            let card = match at {
                Some(at) => {
                    let (old, card) = cards.remove(at);
                    if at != index
                        && let Some(slot) = card.parent()
                    {
                        self.flow.remove(&slot);
                        self.flow.insert(&slot, index as i32);
                    }
                    if old != **item
                        && let Some(button) = card.child().and_downcast::<gtk::Button>()
                    {
                        button.set_child(Some(&card_content(item, self.pictures)));
                    }
                    card
                }
                None => {
                    let card = build(item);
                    self.flow.insert(&card, index as i32);
                    // Focus and activation stay with the button inside.
                    if let Some(slot) = card.parent() {
                        slot.set_focusable(false);
                    }
                    card
                }
            };
            cards.insert(index, ((*item).clone(), card));
        }
        self.section.set_visible(!items.is_empty());
    }
}

/// What must not move on screen while the content of Home changes.
enum HomeAnchor {
    Card { to_continue: bool, path: String },
    Section(gtk::Widget),
}

/// Where the keyboard focus was on Home.
enum HomeFocus {
    Lead,
    Card { path: String, on_remove: bool },
}

impl HomePage {
    pub(crate) fn new(
        surface: &EmptySurface,
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        status_toast: &Rc<StatusToast>,
        items: &[HistoryItem],
    ) -> Self {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.add_css_class("okp-home-page");
        content.set_hexpand(true);
        content.set_halign(gtk::Align::Fill);
        content.set_valign(gtk::Align::Start);
        let narrow = home_is_narrow(page_width(parent));
        if narrow {
            content.add_css_class("is-narrow");
        }

        let see_all = gtk::Button::with_label("All history");
        see_all.add_css_class("okp-home-section-link");
        see_all.set_has_frame(false);
        see_all.set_valign(gtk::Align::Center);
        {
            let surface = surface.clone();
            let parent = parent.clone();
            let state = Rc::clone(state);
            let status_toast = Rc::clone(status_toast);
            see_all.connect_clicked(move |_| {
                surface.show_history(&parent, Rc::clone(&state), Rc::clone(&status_toast));
            });
        }

        // Pictures while there is room for them side by side; rows in one column.
        let flow = if narrow {
            button_flow("okp-recent-tiles", 1)
        } else {
            let flow = button_flow("okp-continue-cards", HOME_CONTINUE_LIMIT as u32);
            flow.set_halign(gtk::Align::Start);
            // Each card carries 6 pixels of its own padding for its hover tint.
            flow.set_column_spacing(2);
            flow.set_row_spacing(6);
            flow
        };
        flow.add_css_class("okp-continue-shelf");
        let to_continue = HomeShelf::new("Continue", flow, !narrow);
        content.append(&to_continue.section);

        let tiles = button_flow("okp-recent-tiles", 3);
        tiles.set_column_spacing(10);
        tiles.set_row_spacing(4);
        let recent = HomeShelf::new("Recently played", tiles, false);
        content.append(&recent.section);

        let movies = gtk::Box::new(gtk::Orientation::Vertical, 12);
        movies.add_css_class("okp-home-movies-section");
        movies.set_hexpand(true);
        movies.set_halign(gtk::Align::Fill);
        movies.set_visible(false);
        content.append(&movies);

        let page = Self {
            content,
            narrow,
            lead: RefCell::default(),
            to_continue,
            recent,
            see_all,
            movies,
            holding: Rc::default(),
        };
        page.fill(surface, parent, state, status_toast, items);
        page
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.content
    }

    pub(crate) fn movies_host(&self) -> &gtk::Box {
        &self.movies
    }

    /// Whether the page is laid out for the width the window has now.
    pub(crate) fn fits(&self, parent: &gtk::ApplicationWindow) -> bool {
        self.narrow == home_is_narrow(page_width(parent))
    }

    /// Show `items` on the page as it is on screen: what the reader is looking at, the
    /// keyboard focus and the item under the pointer stay where they are.
    pub(crate) fn update(
        &self,
        surface: &EmptySurface,
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        status_toast: &Rc<StatusToast>,
        items: &[HistoryItem],
    ) {
        let adjustment = self
            .content
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
            .map(|scroller| scroller.vadjustment());
        let value = adjustment.as_ref().map(|adjustment| adjustment.value());
        let focus = self.focus();
        self.hold_place();
        self.fill(surface, parent, state, status_toast, items);
        if let Some((widget, place)) = focus {
            self.restore_focus(&widget, &place);
        }
        // Moving the focus scrolls to it, and nothing has its new place yet.
        if let (Some(adjustment), Some(value)) = (adjustment, value) {
            adjustment.set_value(value);
        }
    }

    fn fill(
        &self,
        surface: &EmptySurface,
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        status_toast: &Rc<StatusToast>,
        items: &[HistoryItem],
    ) {
        let resumable: Vec<bool> = items
            .iter()
            .map(|item| item.state_kind == HistoryStateKind::Progress)
            .collect();
        let loaded = loaded_lead(surface, &state.borrow(), items);
        let (lead, lead_index) = match loaded {
            Some((lead, index)) => (Some(lead), index),
            None => {
                let index = okp_core::shell_layout::home_lead_index(None, &resumable);
                (
                    items
                        .get(index)
                        .map(|item| LeadModel::from_history(item, false)),
                    Some(index),
                )
            }
        };
        self.set_lead(lead, surface, parent, state, status_toast);

        let (to_continue, recent) = okp_core::shell_layout::home_shelves(
            &resumable,
            lead_index,
            HOME_CONTINUE_LIMIT,
            HOME_RECENT_LIMIT,
        );
        for (shelf, indices, class) in [
            (&self.to_continue, &to_continue, Some("okp-continue-item")),
            (&self.recent, &recent, None),
        ] {
            let shown: Vec<&HistoryItem> = indices.iter().map(|index| &items[*index]).collect();
            shelf.update(&shown, |item| {
                let card = history_card(
                    item,
                    shelf.pictures,
                    surface.clone(),
                    Rc::clone(state),
                    Rc::clone(status_toast),
                );
                if let Some(class) = class {
                    card.add_css_class(class);
                }
                card
            });
        }

        // The link to the whole history belongs to the first shelf there is.
        let heading = if to_continue.is_empty() {
            &self.recent.heading
        } else {
            &self.to_continue.heading
        };
        let current = self.see_all.parent().and_downcast::<gtk::Box>();
        if current.as_ref() != Some(heading) {
            if let Some(current) = current {
                current.remove(&self.see_all);
            }
            heading.append(&self.see_all);
        }
    }

    fn set_lead(
        &self,
        lead: Option<LeadModel>,
        surface: &EmptySurface,
        parent: &gtk::ApplicationWindow,
        state: &Rc<RefCell<PlayerState>>,
        status_toast: &Rc<StatusToast>,
    ) {
        let mut shown = self.lead.borrow_mut();
        if let (Some((old, _)), Some(new)) = (shown.as_ref(), lead.as_ref())
            && old.shows_the_same(new)
        {
            return;
        }
        if shown.as_ref().is_some_and(|(_, old)| is_pressed(old)) {
            // The next poll of the window comes back to it.
            surface.model.borrow_mut().take();
            surface.mark_stale();
            return;
        }
        if let Some((_, old)) = shown.take() {
            self.content.remove(&old);
        }
        if let Some(lead) = lead {
            let widget = home_lead(
                lead.clone(),
                surface.clone(),
                parent,
                Rc::clone(state),
                Rc::clone(status_toast),
            );
            self.content
                .insert_child_after(&widget, None::<&gtk::Widget>);
            *shown = Some((lead, widget));
        }
    }

    fn focus(&self) -> Option<(gtk::Widget, HomeFocus)> {
        let focus = self.content.root()?.focus()?;
        if let Some((_, lead)) = self.lead.borrow().as_ref()
            && focus.is_ancestor(lead)
        {
            return Some((focus, HomeFocus::Lead));
        }
        let within = |card: &gtk::Overlay| focus.is_ancestor(card);
        let (shelf, path) = [&self.to_continue, &self.recent]
            .into_iter()
            .find_map(|shelf| shelf.path_where(within).map(|path| (shelf, path)))?;
        let on_remove = shelf.card(&path)?.child().as_ref() != Some(&focus);
        Some((focus, HomeFocus::Card { path, on_remove }))
    }

    /// Give the focus back when its widget was replaced or changed places.
    fn restore_focus(&self, widget: &gtk::Widget, place: &HomeFocus) {
        // The window still names a widget that was taken out as its focus, and moves the focus
        // on in the next frame unless it is set again. So ask whether the widget is on the page,
        // not whether it has the focus. For one that stayed this changes nothing.
        if widget.is_ancestor(&self.content) {
            widget.grab_focus();
            return;
        }
        match place {
            HomeFocus::Lead => {
                if let Some((_, lead)) = self.lead.borrow().as_ref() {
                    lead.child_focus(gtk::DirectionType::TabForward);
                }
            }
            HomeFocus::Card { path, on_remove } => {
                let card = self
                    .to_continue
                    .card(path)
                    .or_else(|| self.recent.card(path));
                let target = card.and_then(|card| {
                    if *on_remove {
                        card.last_child()
                    } else {
                        card.child()
                    }
                });
                if let Some(target) = target {
                    target.grab_focus();
                }
            }
        }
    }

    /// The item or section the reader is at: the one under the pointer, else the focused
    /// item, else the first section that begins on screen.
    fn anchor(&self, scroller: &gtk::ScrolledWindow) -> Option<HomeAnchor> {
        let shelves = [(true, &self.to_continue), (false, &self.recent)];
        let card_where = |test: &dyn Fn(&gtk::Overlay) -> bool| {
            shelves.iter().find_map(|(to_continue, shelf)| {
                shelf.path_where(test).map(|path| HomeAnchor::Card {
                    to_continue: *to_continue,
                    path,
                })
            })
        };
        let on_screen = |widget: &gtk::Widget| {
            widget.is_mapped()
                && widget.compute_bounds(scroller).is_some_and(|bounds| {
                    bounds.y() >= 0.0 && bounds.y() < scroller.height() as f32
                })
        };
        let hovered =
            |widget: &gtk::Widget| widget.state_flags().contains(gtk::StateFlags::PRELIGHT);
        let sections: [gtk::Widget; 3] = [
            self.to_continue.section.clone().upcast(),
            self.recent.section.clone().upcast(),
            self.movies.clone().upcast(),
        ];
        card_where(&|card| hovered(card.upcast_ref()))
            .or_else(|| {
                let section = sections.iter().find(|section| hovered(section))?;
                Some(HomeAnchor::Section(section.clone()))
            })
            .or_else(|| {
                card_where(&|card| card.focus_child().is_some() && on_screen(card.upcast_ref()))
            })
            .or_else(|| {
                let section = sections.iter().find(|section| on_screen(section))?;
                Some(HomeAnchor::Section(section.clone()))
            })
    }

    /// Before the content changes: when the next layout puts more or less above what the
    /// reader is at, scroll by the difference in the same frame.
    fn hold_place(&self) {
        let Some(scroller) = self
            .content
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
        else {
            return;
        };
        // At the top the reader sees the page from its beginning, whatever that is now.
        if self.holding.get() || scroller.vadjustment().value() < 0.5 {
            return;
        }
        let (Some(anchor), Some(clock)) = (self.anchor(&scroller), self.content.frame_clock())
        else {
            return;
        };
        let content = self.content.clone();
        let top_of = move |widget: &gtk::Widget| {
            widget
                .compute_bounds(&content)
                .map(|bounds| f64::from(bounds.y()))
        };
        let (widget, card) = match anchor {
            HomeAnchor::Section(section) => (section, None),
            HomeAnchor::Card { to_continue, path } => {
                let shelf = if to_continue {
                    &self.to_continue
                } else {
                    &self.recent
                };
                let Some(card) = shelf.card(&path) else {
                    return;
                };
                (shelf.section.clone().upcast(), Some(card))
            }
        };
        let before = (
            top_of(&widget),
            card.as_ref().and_then(|c| top_of(c.upcast_ref())),
        );
        self.holding.set(true);
        self.content.queue_resize();
        let holding = Rc::clone(&self.holding);
        let handler = Rc::new(RefCell::new(None::<glib::SignalHandlerId>));
        let own = Rc::clone(&handler);
        // Connected after the window's own handler, so the new places are known here.
        let id = clock.connect_layout(move |clock| {
            if let Some(id) = own.borrow_mut().take() {
                clock.disconnect(id);
            }
            holding.set(false);
            // An item that left its shelf gives way to the shelf it was in.
            let card = card.as_ref().filter(|card| card.is_ancestor(&widget));
            let (old, new) = match card {
                Some(card) => (before.1, top_of(card.upcast_ref())),
                None => (before.0, top_of(&widget)),
            };
            if widget.is_mapped()
                && let (Some(old), Some(new)) = (old, new)
                && (new - old).abs() >= 0.5
            {
                let adjustment = scroller.vadjustment();
                adjustment.set_value(adjustment.value() + new - old);
            }
        });
        *handler.borrow_mut() = Some(id);
    }
}

/// Where an item came from and how far along it is, on one line.
pub(crate) fn item_meta(item: &HistoryItem) -> String {
    let mut meta = humanize_location(&item.path, &item.location);
    let state_text = media_state_text(item, true);
    if !state_text.is_empty() {
        meta.push_str("  ·  ");
        meta.push_str(&state_text);
    }
    meta
}

fn connect_item_open(
    button: &gtk::Button,
    item: &HistoryItem,
    surface: EmptySurface,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) {
    let source = item.source();
    button.connect_clicked(move |_| {
        if open_listed(&state, &status_toast, &source) {
            surface.close_browse();
        }
    });
}

fn card_content(item: &HistoryItem, pictures: bool) -> gtk::Box {
    if pictures {
        picture_card_content(item)
    } else {
        tile_content(item)
    }
}

/// A Home shelf with the card of `item`, updated as the page updates it.
#[cfg(test)]
pub(crate) fn shelf_card_for_test(item: &HistoryItem) -> impl Fn(&HistoryItem) -> gtk::Widget {
    let shelf = HomeShelf::new("Recent", gtk::FlowBox::new(), true);
    let path = item.path.clone();
    move |item| {
        shelf.update(&[item], |item| {
            let button = gtk::Button::new();
            button.set_child(Some(&card_content(item, true)));
            let card = gtk::Overlay::new();
            card.set_child(Some(&button));
            card
        });
        shelf.card(&path).unwrap().upcast()
    }
}

/// One item to continue, with its picture: the progress runs along the picture's lower
/// edge, the time left is the second line.
fn picture_card_content(item: &HistoryItem) -> gtk::Box {
    let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
    column.set_size_request(CONTINUE_CARD_WIDTH, -1);
    let thumb = media_thumb(item, true, CONTINUE_CARD_WIDTH, CONTINUE_CARD_HEIGHT);
    thumb.add_css_class("okp-continue-card-picture");
    column.append(&thumb);
    let title = gtk::Label::new(Some(&item.title));
    title.add_css_class("okp-continue-card-title");
    title.set_xalign(0.0);
    title.set_width_chars(1);
    title.set_max_width_chars(1);
    title.set_wrap(true);
    title.set_wrap_mode(pango::WrapMode::WordChar);
    title.set_lines(2);
    title.set_ellipsize(pango::EllipsizeMode::End);
    break_without_hyphens(&title);
    column.append(&title);
    let meta = gtk::Label::new(Some(&item_meta(item)));
    meta.add_css_class("okp-continue-card-meta");
    meta.set_xalign(0.0);
    meta.set_width_chars(1);
    meta.set_max_width_chars(1);
    meta.set_ellipsize(pango::EllipsizeMode::End);
    column.append(&meta);
    column
}

/// One recent item as a compact row: its picture or glyph, its title on up to two lines,
/// and where it came from with how far along it is.
fn tile_content(item: &HistoryItem) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.append(&media_thumb(
        item,
        true,
        MEDIA_THUMB_WIDTH,
        MEDIA_THUMB_HEIGHT,
    ));
    let text = gtk::Box::new(gtk::Orientation::Vertical, 3);
    text.set_valign(gtk::Align::Center);
    text.set_hexpand(true);
    text.set_margin_end(32);
    let title = gtk::Label::new(Some(&item.title));
    title.add_css_class("okp-recent-tile-title");
    title.set_xalign(0.0);
    title.set_width_chars(12);
    title.set_max_width_chars(26);
    title.set_wrap(true);
    title.set_wrap_mode(pango::WrapMode::WordChar);
    title.set_lines(2);
    title.set_ellipsize(pango::EllipsizeMode::End);
    break_without_hyphens(&title);
    text.append(&title);
    let meta = gtk::Label::new(Some(&item_meta(item)));
    meta.add_css_class("okp-recent-tile-meta");
    meta.set_xalign(0.0);
    meta.set_width_chars(1);
    meta.set_ellipsize(pango::EllipsizeMode::End);
    text.append(&meta);
    row.append(&text);
    row
}

/// The button that opens a history item, as a picture card or a compact row, with its
/// "Remove from history".
fn history_card(
    item: &HistoryItem,
    pictures: bool,
    surface: EmptySurface,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Overlay {
    let button = gtk::Button::new();
    button.add_css_class(if pictures {
        "okp-continue-card"
    } else {
        "okp-recent-tile"
    });
    button.set_has_frame(false);
    button.set_tooltip_text(Some(&okp_core::playlist::history_key_display(&item.path)));
    button.set_child(Some(&card_content(item, pictures)));
    connect_item_open(
        &button,
        item,
        surface.clone(),
        Rc::clone(&state),
        Rc::clone(&status_toast),
    );

    let wrap = gtk::Overlay::new();
    wrap.set_child(Some(&button));
    let remove = gtk::Button::from_icon_name("okp-window-close-symbolic");
    if pictures {
        wrap.add_css_class("okp-history-card-wrap");
        remove.add_css_class("okp-history-card-remove");
        remove.set_valign(gtk::Align::Start);
        remove.set_margin_top(6);
    } else {
        wrap.add_css_class("okp-history-row-wrap");
        remove.add_css_class("okp-history-row-remove");
        remove.set_valign(gtk::Align::Center);
    }
    remove.set_has_frame(false);
    remove.set_focus_on_click(false);
    remove.set_tooltip_text(Some("Remove from history"));
    remove.set_halign(gtk::Align::End);
    remove.set_margin_end(6);
    let source = item.source();
    remove.connect_clicked(move |_| {
        remove_history_source(&surface, &state, &status_toast, &source);
    });
    wrap.add_overlay(&remove);
    wrap
}

/// The one thing Home offers to go back to. A film's still fills the band behind the text;
/// an album shows its cover as a card. Loaded media says so and returns to where it is
/// instead of loading again.
pub(crate) fn home_lead(
    model: LeadModel,
    surface: EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Overlay {
    let lead = gtk::Overlay::new();
    lead.add_css_class("okp-lead");
    if model.live {
        lead.add_css_class("is-active");
    }
    lead.set_hexpand(true);
    lead.set_halign(gtk::Align::Fill);
    lead.set_overflow(gtk::Overflow::Hidden);

    let backdrop = gtk::Box::new(gtk::Orientation::Vertical, 0);
    backdrop.add_css_class("okp-lead-backdrop");
    backdrop.set_hexpand(true);
    lead.set_child(Some(&backdrop));

    let cover_frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    cover_frame.add_css_class("okp-lead-cover");
    cover_frame.set_valign(gtk::Align::Center);
    cover_frame.set_hexpand(false);
    cover_frame.set_visible(false);
    // A still is cropped on its upper third (`fit` below sizes it): faces and title cards
    // sit there, and a centred crop of a 16:9 frame to the band cuts them.
    let still = match &model.art {
        LeadArt::Poster(path, _) => Some(gtk::Picture::for_filename(path)),
        LeadArt::Backdrop(texture) => Some(gtk::Picture::for_paintable(texture)),
        _ => None,
    };
    if let Some(picture) = &still {
        picture.add_css_class("okp-lead-picture");
        picture.set_can_target(false);
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Cover);
        picture.set_valign(gtk::Align::Start);
        lead.add_overlay(picture);
        lead.set_measure_overlay(picture, false);
        lead.add_css_class("has-art");
    }
    match &model.art {
        LeadArt::Poster(..) | LeadArt::Backdrop(_) => {}
        LeadArt::Cover(texture) => {
            // The cover's own colours, out of focus, tint the band behind the sharp card.
            let ambient = gtk::Picture::for_paintable(texture);
            ambient.add_css_class("okp-lead-ambient");
            ambient.set_can_target(false);
            ambient.set_can_shrink(true);
            ambient.set_content_fit(gtk::ContentFit::Cover);
            lead.add_overlay(&ambient);
            lead.set_measure_overlay(&ambient, false);
            lead.add_css_class("has-cover");
            cover_frame.set_visible(true);
        }
        LeadArt::Sleeve { .. } => {
            lead.add_css_class("has-cover");
            cover_frame.set_visible(true);
        }
        LeadArt::Glyph { .. } => lead.add_css_class("is-plain"),
    }
    let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
    scrim.add_css_class("okp-lead-scrim");
    scrim.set_can_target(false);
    lead.add_overlay(&scrim);
    lead.set_measure_overlay(&scrim, false);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 28);
    row.add_css_class("okp-lead-row");
    // A still is read from its lower-left corner, like a title card; a cover and its text
    // sit on one centre line.
    row.set_valign(
        if matches!(model.art, LeadArt::Poster(..) | LeadArt::Backdrop(_)) {
            gtk::Align::End
        } else {
            gtk::Align::Center
        },
    );
    row.append(&cover_frame);

    if let LeadArt::Glyph { audio } = model.art {
        let tile = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        tile.add_css_class("okp-lead-glyph");
        tile.set_size_request(64, 64);
        tile.set_valign(gtk::Align::Center);
        tile.set_hexpand(false);
        let glyph = gtk::Image::from_icon_name(if audio {
            "okp-audio-x-generic-symbolic"
        } else {
            "okp-video-x-generic-symbolic"
        });
        glyph.set_pixel_size(26);
        glyph.set_hexpand(true);
        glyph.set_halign(gtk::Align::Center);
        glyph.set_valign(gtk::Align::Center);
        tile.append(&glyph);
        row.append(&tile);
    }

    let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
    body.add_css_class("okp-lead-text");
    body.set_hexpand(true);
    body.set_valign(gtk::Align::Center);

    let eyebrow = gtk::Label::new(Some(model.eyebrow));
    eyebrow.add_css_class("okp-lead-eyebrow");
    eyebrow.set_xalign(0.0);
    body.append(&eyebrow);

    let title = gtk::Label::new(Some(&model.title));
    title.add_css_class("okp-lead-title");
    title.set_tooltip_text(Some(&model.title));
    title.set_xalign(0.0);
    title.set_width_chars(8);
    title.set_max_width_chars(30);
    title.set_wrap(true);
    title.set_wrap_mode(pango::WrapMode::WordChar);
    title.set_lines(2);
    title.set_ellipsize(pango::EllipsizeMode::End);
    body.append(&title);

    let meta = gtk::Label::new(Some(&model.meta));
    meta.add_css_class("okp-lead-meta");
    meta.set_xalign(0.0);
    meta.set_width_chars(1);
    meta.set_ellipsize(pango::EllipsizeMode::End);
    meta.set_visible(!model.meta.is_empty());
    body.append(&meta);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    actions.add_css_class("okp-lead-actions");
    let primary = icon_text_button(
        match model.action {
            LeadAction::Play(_) | LeadAction::Jellyfin { .. } => {
                "okp-media-playback-start-symbolic"
            }
            LeadAction::ReturnToVideo => "okp-view-fullscreen-symbolic",
            LeadAction::OpenNowPlaying => "okp-audio-x-generic-symbolic",
        },
        model.button,
    );
    primary.add_css_class("okp-lead-primary");
    primary.set_valign(gtk::Align::Center);
    {
        let action = model.action.clone();
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        let surface = surface.clone();
        primary.connect_clicked(move |_| match &action {
            // It is already loaded: show it, where it is, without a reload.
            LeadAction::ReturnToVideo => surface.close_browse(),
            LeadAction::OpenNowPlaying => surface.show_now_playing(),
            LeadAction::Jellyfin { id, position } => {
                surface.library.play_home_movie(id.clone(), *position);
            }
            LeadAction::Play(source) => {
                if open_listed(&state, &status_toast, source) {
                    surface.close_browse();
                }
            }
        });
    }
    actions.append(&primary);

    // How far along, beside the button: a thin bar with the time left under it.
    if model.progress.is_some() || !model.state_text.is_empty() {
        let progress_column = gtk::Box::new(gtk::Orientation::Vertical, 5);
        progress_column.add_css_class("okp-lead-progress-column");
        progress_column.set_valign(gtk::Align::Center);
        if let Some(fraction) = model.progress {
            let progress = gtk::ProgressBar::new();
            progress.add_css_class("okp-lead-progress");
            progress.set_fraction(fraction);
            progress_column.append(&progress);
        }
        if !model.state_text.is_empty() {
            let state_label = gtk::Label::new(Some(&model.state_text));
            state_label.add_css_class("okp-lead-state");
            state_label.set_xalign(0.0);
            progress_column.append(&state_label);
        }
        actions.append(&progress_column);
    }

    if let Some(item) = model.history.as_ref() {
        actions.append(&lead_more_button(
            item,
            surface.clone(),
            parent,
            Rc::clone(&state),
            Rc::clone(&status_toast),
        ));
    }
    body.append(&actions);
    row.append(&body);
    lead.add_overlay(&row);
    lead.set_measure_overlay(&row, true);

    // The band's height follows the window, never the artwork.
    let cover_art = match &model.art {
        LeadArt::Cover(texture) => Some((Some(texture.clone()), String::new(), None)),
        LeadArt::Sleeve { album, artist } => Some((None, album.clone(), artist.clone())),
        _ => None,
    };
    let fit = {
        let lead = lead.downgrade();
        let backdrop = backdrop.clone();
        let cover_frame = cover_frame.clone();
        let parent = parent.downgrade();
        let cover_size = Cell::new(0);
        move |content_width: i32| {
            let window_height = parent.upgrade().map_or(0, |window| {
                if window.height() > 0 {
                    window.height()
                } else {
                    window.default_height()
                }
            });
            let height = okp_core::shell_layout::home_band_height(content_width, window_height);
            if backdrop.height_request() != height {
                backdrop.set_size_request(-1, height);
            }
            if let Some(picture) = &still {
                // The band is the page less its gutters; the picture is made taller than
                // the band and clipped, so the part it shows is the still's upper third.
                let gutter = if home_is_narrow(content_width) {
                    32
                } else {
                    48
                };
                let aspect = picture
                    .paintable()
                    .map_or(16.0 / 9.0, |paintable| paintable.intrinsic_aspect_ratio());
                let cover = okp_core::shell_layout::focal_cover_height(
                    content_width - gutter,
                    height,
                    aspect,
                    okp_core::shell_layout::HOME_STILL_FOCAL_Y,
                );
                if picture.height_request() != cover {
                    picture.set_size_request(-1, cover);
                }
            }
            if let Some(lead) = lead.upgrade() {
                if home_is_narrow(content_width) {
                    lead.add_css_class("is-narrow");
                } else {
                    lead.remove_css_class("is-narrow");
                }
            }
            if let Some((texture, album, artist)) = &cover_art {
                let size = okp_core::shell_layout::home_cover_size(content_width, height);
                if cover_size.replace(size) != size {
                    while let Some(child) = cover_frame.first_child() {
                        cover_frame.remove(&child);
                    }
                    cover_frame.append(&crate::music_view::rounded_artwork(
                        texture.as_ref(),
                        album,
                        artist.as_deref(),
                        size,
                        "okp-lead-cover-art",
                    ));
                }
            }
        }
    };
    fit(page_width(parent));
    // The page outlives its lead: a lead that is gone must not follow the page's width.
    let following = Rc::new(RefCell::new(
        None::<(gtk::Adjustment, glib::SignalHandlerId)>,
    ));
    {
        let following = Rc::clone(&following);
        lead.connect_unmap(move |_| {
            if let Some((adjustment, handler)) = following.borrow_mut().take() {
                adjustment.disconnect(handler);
            }
        });
    }
    lead.connect_map(move |lead| {
        let Some(page) = lead
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
        else {
            return;
        };
        if page.width() > 0 {
            fit(page.width());
        }
        let fit = fit.clone();
        let adjustment = page.hadjustment();
        let handler = adjustment.connect_page_size_notify(move |adjustment| {
            let width = adjustment.page_size() as i32;
            if width > 0 {
                fit(width);
            }
        });
        *following.borrow_mut() = Some((adjustment, handler));
    });
    lead
}

fn lead_more_button(
    item: &HistoryItem,
    surface: EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::MenuButton {
    let more_button = gtk::MenuButton::builder()
        .icon_name("okp-view-more-symbolic")
        .build();
    more_button.add_css_class("okp-lead-more");
    more_button.set_has_frame(false);
    more_button.set_valign(gtk::Align::Center);
    more_button.set_tooltip_text(Some("Details and actions"));
    let more_popover = gtk::Popover::new();
    more_popover.add_css_class("okp-browse-popover");
    more_popover.set_has_arrow(false);
    let more_list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    more_list.add_css_class("okp-history-actions-popover");
    let detail_title = gtk::Label::new(Some(&item.title));
    detail_title.add_css_class("okp-lead-detail-title");
    detail_title.set_xalign(0.0);
    detail_title.set_max_width_chars(40);
    detail_title.set_ellipsize(pango::EllipsizeMode::End);
    more_list.append(&detail_title);
    let detail_path = gtk::Label::new(Some(&okp_core::playlist::history_key_display(&item.path)));
    detail_path.add_css_class("okp-lead-detail-path");
    detail_path.set_xalign(0.0);
    detail_path.set_max_width_chars(46);
    detail_path.set_ellipsize(pango::EllipsizeMode::Middle);
    more_list.append(&detail_path);
    more_list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let show_in_history =
        history_action_button("okp-document-open-recent-symbolic", "Show in History");
    {
        let surface = surface.clone();
        let parent = parent.clone();
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        let popover = more_popover.clone();
        show_in_history.connect_clicked(move |_| {
            popover.popdown();
            surface.show_history(&parent, Rc::clone(&state), Rc::clone(&status_toast));
        });
    }
    more_list.append(&show_in_history);
    let remove = history_action_button("okp-list-remove-symbolic", "Remove from history");
    {
        let source = item.source();
        let popover = more_popover.clone();
        remove.connect_clicked(move |_| {
            popover.popdown();
            remove_history_source(&surface, &state, &status_toast, &source);
        });
    }
    more_list.append(&remove);
    more_popover.set_child(Some(&more_list));
    more_button.set_popover(Some(&more_popover));
    more_button
}

/// An empty Home: whatever is loaded right now, one place to open something, and the
/// libraries. Everything flows from the page's top-left corner and wraps by itself, so a
/// window that is resized needs nothing recomputed.
pub(crate) fn start_page(
    surface: EmptySurface,
    parent: &gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    status_toast: Rc<StatusToast>,
) -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    page.add_css_class("okp-home-page");
    page.add_css_class("okp-start");
    page.set_hexpand(true);
    page.set_halign(gtk::Align::Fill);
    page.set_valign(gtk::Align::Start);
    if home_is_narrow(page_width(parent)) {
        page.add_css_class("is-narrow");
    }

    let loaded = loaded_lead(&surface, &state.borrow(), &[]);
    let has_lead = loaded.is_some();
    if let Some((lead, _)) = loaded {
        page.append(&home_lead(
            lead,
            surface.clone(),
            parent,
            Rc::clone(&state),
            Rc::clone(&status_toast),
        ));
    }

    let has_jellyfin = crate::jellyfin_view::LibrarySurface::has_saved_session();
    // A connected library has something better than an empty canvas: a film from it leads
    // (filled in when its backdrop arrives), and opening a file is one compact row.
    let jellyfin_lead = gtk::Box::new(gtk::Orientation::Vertical, 0);
    jellyfin_lead.add_css_class("okp-home-jellyfin-lead");
    jellyfin_lead.set_visible(false);
    if !has_lead && has_jellyfin {
        page.append(&jellyfin_lead);
        *surface.home_jellyfin_lead_host.borrow_mut() = Some((
            jellyfin_lead.clone(),
            Rc::clone(&state),
            Rc::clone(&status_toast),
        ));
    }
    let compact = has_jellyfin && !has_lead;

    let band = gtk::Box::new(gtk::Orientation::Vertical, 0);
    band.add_css_class("okp-start-band");
    if has_lead {
        band.add_css_class("is-secondary");
    } else if compact {
        band.add_css_class("is-compact");
    } else {
        let mark = launcher_brand_tile(44, "okp-start-mark");
        mark.set_halign(gtk::Align::Start);
        band.append(&mark);
    }
    let title = gtk::Label::new(Some(if has_lead {
        "Play something else"
    } else {
        "Play something"
    }));
    title.add_css_class("okp-start-title");
    title.set_xalign(0.0);
    reflowing_copy(&title);
    title.set_visible(!compact);
    band.append(&title);
    let copy = gtk::Label::new(Some(
        "Drop a video, a song or a folder anywhere in this window.",
    ));
    copy.add_css_class("okp-start-copy");
    copy.set_xalign(0.0);
    reflowing_copy(&copy);
    copy.set_visible(!compact);
    band.append(&copy);
    let (open_file_key, open_link_key) = {
        let state = state.borrow();
        (
            crate::keyboard::shortcut_hint(&state.settings, ShortcutAction::OpenFile),
            crate::keyboard::shortcut_hint(&state.settings, ShortcutAction::OpenUrl),
        )
    };
    let with_key = |text: &str, key: &str| {
        if key.is_empty() {
            text.to_owned()
        } else {
            format!("{text} ({key})")
        }
    };

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    buttons.add_css_class("okp-start-buttons");
    let open_file = icon_text_button("okp-document-open-symbolic", "Open file…");
    open_file.add_css_class("okp-start-primary");
    open_file.set_tooltip_text(Some(&with_key(
        "Open a video, music or a folder",
        &open_file_key,
    )));
    {
        let parent = parent.clone();
        let state = Rc::clone(&state);
        let status_toast = Rc::clone(&status_toast);
        open_file.connect_clicked(move |_| {
            open_media_dialog(&parent, Rc::clone(&state), Rc::clone(&status_toast));
        });
    }
    buttons.append(&open_file);
    let open_link = icon_text_button("okp-insert-link-symbolic", "Open link…");
    open_link.add_css_class("okp-start-secondary");
    open_link.set_tooltip_text(Some(&with_key(
        "Play a YouTube link or any stream URL",
        &open_link_key,
    )));
    {
        let parent = parent.clone();
        let state = Rc::clone(&state);
        open_link.connect_clicked(move |_| {
            open_url_dialog(&parent, Rc::clone(&state));
        });
    }
    buttons.append(&open_link);
    if compact {
        let hint = gtk::Label::new(Some("or drop anything here"));
        hint.add_css_class("okp-start-strip-hint");
        hint.set_valign(gtk::Align::Center);
        buttons.append(&hint);
    }
    band.append(&buttons);

    // The keys that do these things, read from the bindings in use.
    let keys = gtk::FlowBox::new();
    keys.add_css_class("okp-start-keys");
    keys.set_selection_mode(gtk::SelectionMode::None);
    // As in `button_flow`: otherwise the keys stack over what is below them.
    keys.set_homogeneous(true);
    keys.set_halign(gtk::Align::Start);
    keys.set_min_children_per_line(1);
    keys.set_max_children_per_line(3);
    keys.set_column_spacing(18);
    keys.set_row_spacing(6);
    keys.set_margin_top(18);
    keys.set_can_target(false);
    for (key, action) in [
        (open_file_key.as_str(), "Open file"),
        (open_link_key.as_str(), "Open link"),
        ("Ctrl+K", "Search or paste a link"),
    ] {
        if key.is_empty() {
            continue;
        }
        let hint = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let cap = gtk::Label::new(Some(key));
        cap.add_css_class("okp-start-key");
        hint.append(&cap);
        let what = gtk::Label::new(Some(action));
        what.add_css_class("okp-start-key-action");
        hint.append(&what);
        keys.append(&hint);
    }
    release_flow_focus(&keys);
    keys.set_visible(!compact);
    band.append(&keys);
    page.append(&band);

    let libraries = gtk::Box::new(gtk::Orientation::Vertical, 10);
    libraries.add_css_class("okp-home-section");
    libraries.append(&section_heading("Libraries"));
    let rows = button_flow("okp-start-libraries", 2);
    rows.set_column_spacing(10);
    rows.set_row_spacing(8);
    // Back onto the lead's left edge: the section sits 6 pixels outside it for the tiles.
    rows.set_margin_start(6);
    rows.set_margin_end(6);
    let music_row = start_library_row(
        "okp-audio-x-generic-symbolic",
        "Music",
        "Albums on this computer and Jellyfin",
    );
    {
        let surface = surface.clone();
        music_row.connect_clicked(move |_| surface.show_music());
    }
    rows.append(&music_row);
    let jellyfin_row = start_library_row(
        "okp-network-server-symbolic",
        "Jellyfin",
        if has_jellyfin {
            "Movies, shows and music"
        } else {
            "Connect your media server"
        },
    );
    {
        let surface = surface.clone();
        jellyfin_row.connect_clicked(move |_| surface.show_library());
    }
    rows.append(&jellyfin_row);
    release_flow_focus(&rows);
    libraries.append(&rows);

    // Films from a connected library are worth more than white space on a first run: with
    // a connection they come straight under the open row, before the list of libraries.
    let movies_section = gtk::Box::new(gtk::Orientation::Vertical, 12);
    movies_section.add_css_class("okp-home-movies-section");
    movies_section.set_hexpand(true);
    movies_section.set_visible(false);
    *surface.home_movies_host.borrow_mut() = Some(movies_section.clone());
    if compact {
        page.append(&movies_section);
        page.append(&libraries);
    } else {
        page.append(&libraries);
        page.append(&movies_section);
    }
    page
}

fn start_library_row(icon_name: &str, title: &str, detail: &str) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("okp-start-library");
    button.set_has_frame(false);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    badge.add_css_class("okp-start-library-icon");
    badge.set_size_request(36, 36);
    badge.set_valign(gtk::Align::Center);
    badge.set_hexpand(false);
    badge.set_vexpand(false);
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(17);
    icon.set_hexpand(true);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
    badge.append(&icon);
    row.append(&badge);
    let words = gtk::Box::new(gtk::Orientation::Vertical, 2);
    words.set_valign(gtk::Align::Center);
    words.set_hexpand(true);
    let heading = gtk::Label::new(Some(title));
    heading.add_css_class("okp-start-library-title");
    heading.set_xalign(0.0);
    words.append(&heading);
    let sub = gtk::Label::new(Some(detail));
    sub.add_css_class("okp-start-library-detail");
    sub.set_xalign(0.0);
    sub.set_wrap(true);
    sub.set_wrap_mode(pango::WrapMode::WordChar);
    sub.set_width_chars(16);
    sub.set_max_width_chars(30);
    words.append(&sub);
    row.append(&words);
    let chevron = gtk::Image::from_icon_name("okp-go-next-symbolic");
    chevron.add_css_class("okp-start-library-chevron");
    chevron.set_pixel_size(14);
    chevron.set_valign(gtk::Align::Center);
    row.append(&chevron);
    button.set_child(Some(&row));
    button
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: HistoryStateKind, label: &str) -> HistoryItem {
        let mut item = crate::tests::recents_fixture_item("Episode", "Videos");
        item.state_kind = kind;
        item.state_label = label.to_owned();
        item
    }

    #[test]
    fn every_surface_names_a_state_the_same_way() {
        let progress = item(HistoryStateKind::Progress, "59m left");
        assert_eq!(media_state_text(&progress, true), "59m left");
        assert_eq!(media_state_text(&progress, false), "Missing");
        assert_eq!(
            media_state_text(&item(HistoryStateKind::Finished, "Finished"), true),
            "Finished"
        );
        // A row never prints a state it does not know.
        for unknown in ["Duration unknown", "0%", "1m in · 0%"] {
            assert_eq!(
                media_state_text(&item(HistoryStateKind::Progress, unknown), true),
                "",
                "{unknown}"
            );
        }
        assert_eq!(
            media_state_text(&item(HistoryStateKind::Progress, "40%"), true),
            "40%"
        );
        assert_eq!(
            media_state_text(&item(HistoryStateKind::Barely, "1m in"), true),
            ""
        );
    }

    #[test]
    fn a_lead_from_history_resumes_and_a_loaded_one_returns() {
        let mut resumable = item(HistoryStateKind::Progress, "59m left");
        resumable.progress = 0.4;
        let lead = LeadModel::from_history(&resumable, false);
        assert_eq!(lead.eyebrow, "Continue watching");
        assert_eq!(lead.button, "Resume");
        assert_eq!(lead.state_text, "59m left");
        assert_eq!(lead.progress, Some(0.4));
        assert!(!lead.live);
        assert!(matches!(lead.action, LeadAction::Play(_)));
        // No poster on disk: a glyph, never an invented picture.
        assert!(matches!(lead.art, LeadArt::Glyph { audio: false }));

        // The same item while it is loaded in this window: it is returned to, not reloaded,
        // and it prints no position that would go stale under the reader.
        let loaded = LeadModel::from_history(&resumable, true);
        assert_eq!(loaded.eyebrow, "Now playing");
        assert_eq!(loaded.button, "Return to video");
        assert!(loaded.live);
        assert!(loaded.state_text.is_empty());
        assert_eq!(loaded.progress, None);
        assert!(matches!(loaded.action, LeadAction::ReturnToVideo));

        let finished =
            LeadModel::from_history(&item(HistoryStateKind::Finished, "Finished"), false);
        assert_eq!(finished.eyebrow, "Recently played");
        assert_eq!(finished.button, "Play");
        assert_eq!(finished.progress, None);
    }

    #[test]
    fn a_loaded_album_leads_with_its_own_names_and_opens_now_playing() {
        let chip = crate::music_view::MusicChip {
            title: "Between Signals".to_owned(),
            artist: "Night Harbour".to_owned(),
            album: "Evening Transit".to_owned(),
            position: 12.0,
            duration: 180.0,
            paused: false,
            texture: None,
            key: "local:evening-transit".to_owned(),
        };
        let lead = LeadModel::from_album(&chip);
        assert_eq!(lead.title, "Between Signals");
        assert_eq!(lead.meta, "Night Harbour  ·  Evening Transit");
        assert_eq!(lead.button, "Open Now Playing");
        assert!(lead.live);
        assert!(matches!(lead.action, LeadAction::OpenNowPlaying));
        // No embedded picture: the sleeve Music draws for the album, not a film glyph.
        assert!(matches!(
            &lead.art,
            LeadArt::Sleeve { album, artist }
                if album == "Evening Transit" && artist.as_deref() == Some("Night Harbour")
        ));
        assert!(lead.history.is_none());

        // A loose audio file has no album to draw a sleeve for.
        let loose = crate::music_view::MusicChip {
            artist: String::new(),
            album: String::new(),
            ..chip
        };
        let lead = LeadModel::from_album(&loose);
        assert_eq!(lead.meta, "");
        assert!(matches!(lead.art, LeadArt::Glyph { audio: true }));
    }

    #[test]
    fn a_film_history_does_not_list_still_leads_while_it_is_loaded() {
        let lead = LeadModel::from_loaded_video(
            "Field Study".to_owned(),
            "/home/user/Videos/Field Study.mkv",
        );
        assert_eq!(lead.eyebrow, "Now playing");
        assert_eq!(lead.title, "Field Study");
        assert_eq!(lead.meta, "Videos");
        assert_eq!(lead.button, "Return to video");
        assert!(matches!(lead.action, LeadAction::ReturnToVideo));
        assert!(lead.history.is_none());
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_missing_picture_is_a_glyph_at_the_same_size_as_a_picture() {
        crate::tests::on_gtk_thread(|| {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("frame.png");
            let pixels =
                gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 640, 360)
                    .unwrap();
            pixels.fill(0x4488aaff);
            pixels.savev(&path, "png", &[]).unwrap();

            let mut with_art = item(HistoryStateKind::Progress, "5m left");
            with_art.poster_path = Some(path.to_string_lossy().into_owned());
            let plain = item(HistoryStateKind::Progress, "5m left");
            for (subject, available, class) in [
                (&with_art, true, "has-art"),
                (&plain, true, "is-video"),
                (&plain, false, "is-missing"),
                // Media that is gone shows no frame, even when one is still cached.
                (&with_art, false, "is-missing"),
            ] {
                let thumb = media_thumb(subject, available, MEDIA_THUMB_WIDTH, MEDIA_THUMB_HEIGHT);
                assert!(thumb.has_css_class(class), "{class}");
                let (_, width, _, _) = thumb.measure(gtk::Orientation::Horizontal, -1);
                let (_, height, _, _) = thumb.measure(gtk::Orientation::Vertical, -1);
                assert_eq!((width, height), (MEDIA_THUMB_WIDTH, MEDIA_THUMB_HEIGHT));
            }
        });
    }

    #[test]
    #[ignore = "requires GTK on Wayland or X11"]
    fn a_late_poster_does_not_move_the_rows_under_the_lead_and_the_lead_fits_440() {
        crate::tests::on_gtk_thread(|| {
            let _css = crate::tests::AppStylesheet::install();
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("frame.png");
            let pixels =
                gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 960, 540)
                    .unwrap();
            pixels.fill(0x4488aaff);
            pixels.savev(&path, "png", &[]).unwrap();
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let toast = Rc::new(StatusToast::new());
            for (width, height) in [(1716, 1080), (960, 540), (440, 800)] {
                let window = gtk::ApplicationWindow::builder()
                    .default_width(width)
                    .default_height(height)
                    .build();
                let surface = build_empty_surface(&window, state.clone(), toast.clone());
                let build = |poster_path: Option<String>| {
                    let mut subject = item(HistoryStateKind::Progress, "5m left");
                    subject.poster_path = poster_path;
                    subject.progress = 0.3;
                    home_lead(
                        LeadModel::from_history(&subject, false),
                        surface.clone(),
                        &window,
                        state.clone(),
                        toast.clone(),
                    )
                };
                let band = okp_core::shell_layout::home_band_height(width, height);
                let plain = build(None);
                let with_art = build(Some(path.to_string_lossy().into_owned()));
                assert_eq!(
                    plain.measure(gtk::Orientation::Vertical, width).1,
                    band,
                    "at {width}x{height}"
                );
                assert_eq!(with_art.measure(gtk::Orientation::Vertical, width).1, band);
                // The picture is the band's background: it adds nothing to the least width
                // the page can take. The plain variant carries a 64 px glyph tile beside the
                // text. Each layout has to fit the narrowest page it is used on, less the
                // page gutters: 440 pixels for the narrow one, and the width where the page
                // turns narrow for the wide one, or the window could not shrink to it.
                let room = if home_is_narrow(width) {
                    440 - 32
                } else {
                    okp_core::shell_layout::HOME_NARROW_WIDTH - 48
                };
                let least = with_art.measure(gtk::Orientation::Horizontal, -1).0;
                let plain_least = plain.measure(gtk::Orientation::Horizontal, -1).0;
                assert!(least <= room, "least width {least} at {width}x{height}");
                assert!(
                    plain_least <= room,
                    "plain least width {plain_least} at {width}x{height}"
                );
                assert!(
                    least <= plain_least,
                    "poster widened the lead from {plain_least} to {least} at {width}x{height}"
                );
                window.close();
            }
        });
    }

    fn xdotool(arguments: &[&str]) {
        let status = Command::new("xdotool").args(arguments).status();
        assert!(status.expect("xdotool runs").success());
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < end, "{what}");
            crate::tests::settle_main_loop(1);
        }
    }

    /// Put the pointer on the middle of `target`. Where the window is on the screen is not known
    /// without a window manager, so the first place only tells how far it is.
    fn point_at(target: &gtk::Widget) {
        let window = target.root().unwrap();
        let place = target.compute_bounds(&window).expect("it is laid out");
        let surface = target.native().and_then(|native| native.surface()).unwrap();
        let pointer = target.display().default_seat().and_then(|s| s.pointer());
        let pointer = pointer.expect("a pointer");
        let (mut x, mut y) = (400.0, 300.0);
        for _ in 0..3 {
            xdotool(&["mousemove", &format!("{x:.0}"), &format!("{y:.0}")]);
            crate::tests::settle_main_loop(20);
            let (at_x, at_y, _) = surface.device_position(&pointer).expect("over the window");
            x += f64::from(place.x() + place.width() / 2.0) - at_x;
            y += f64::from(place.y() + place.height() / 2.0) - at_y;
        }
    }

    /// The film changes while the viewer presses "Return to video": the click counts, and Home
    /// names the new film as soon as nothing is pressed.
    #[test]
    #[ignore = "needs an X display and xdotool; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn a_lead_that_changes_under_a_press_does_not_lose_the_click() {
        crate::tests::on_gtk_thread(|| {
            for (listed, press) in [
                (true, "the button"),
                (true, "the button with a key"),
                (true, "the title"),
                (true, "the menu"),
                // Nothing is in History: another page of Home, with the same card.
                (false, "the button"),
                (false, "the title"),
            ] {
                let folder = tempfile::tempdir().unwrap();
                let films = [("First", 900.0, 1), ("Second", 600.0, 2)];
                let films = if listed { &films[..] } else { &[] };
                let state = Rc::new(RefCell::new(PlayerState {
                    settings: settings::SettingsStore::open_at(folder.path().join("settings.json")),
                    history: crate::tests::history_of(folder.path(), "one", films),
                    current_file: Some(folder.path().join("First.mkv")),
                    ..PlayerState::default()
                }));
                let window = gtk::ApplicationWindow::builder()
                    .default_width(1000)
                    .default_height(600)
                    .build();
                let toast = Rc::new(crate::StatusToast::new());
                let surface = build_empty_surface(&window, Rc::clone(&state), Rc::clone(&toast));
                window.set_child(Some(surface.widget()));
                window.present();
                surface.set_has_media(true);
                surface.open_browse(
                    IdlePage::Welcome,
                    &window,
                    Rc::clone(&state),
                    Rc::clone(&toast),
                );
                let part = |class: &str| {
                    let found =
                        crate::tests::descendants_with_class(surface.widget().upcast_ref(), class);
                    assert_eq!(found.len(), 1, "{class}");
                    found[0].clone()
                };
                let title = || {
                    let title = part("okp-lead-title").downcast::<gtk::Label>().unwrap();
                    title.text().to_string()
                };
                let poll = || surface.refresh_when_stale(&window, &state, Rc::clone(&toast));
                until("Home is on screen", || part("okp-lead-primary").width() > 0);
                crate::tests::settle_main_loop(40);
                assert_eq!(title(), "First");

                let target = part(match press {
                    "the title" => "okp-lead-title",
                    "the menu" => "okp-lead-more",
                    _ => "okp-lead-primary",
                });
                let menu = target.downcast_ref::<gtk::MenuButton>();
                let by_key = press == "the button with a key";
                if by_key {
                    // GTK holds the button down for a moment, and clicks then.
                    assert!(target.activate());
                    assert!(is_pressed(&part("okp-lead")));
                } else if let Some(menu) = menu {
                    menu.popup();
                    until("the menu opens", || is_pressed(&part("okp-lead")));
                } else {
                    point_at(&target);
                    xdotool(&["mousedown", "1"]);
                    until("the press arrives", || is_pressed(&part("okp-lead")));
                }
                state.borrow_mut().current_file = Some(folder.path().join("Second.mkv"));
                surface.mark_stale();
                poll();
                if !by_key {
                    crate::tests::settle_main_loop(5);
                    poll(); // it is still pressed
                }
                assert!(target.is_ancestor(&window), "{press}: its widget is gone");
                if let Some(menu) = menu {
                    menu.popdown();
                } else if !by_key {
                    xdotool(&["mouseup", "1"]);
                }
                if target.has_css_class("okp-lead-primary") {
                    until("the click returns to the video", || {
                        !surface.is_browsing_overlay()
                    });
                } else {
                    until("the release arrives", || !is_pressed(&part("okp-lead")));
                    poll();
                    assert_eq!(title(), "Second", "nobody has to touch Home for it");
                }
                window.destroy();
            }
        });
    }
}
