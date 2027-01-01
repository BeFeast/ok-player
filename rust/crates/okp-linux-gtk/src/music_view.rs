//! OK Player III Music and Now Playing pages, and the Music bar under them.
//!
//! Music browses both connected Jellyfin Music libraries (`collection == "music"`) and the
//! local library (`okp-core::music_library`, including embedded ID3v2/FLAC/MP4 cover art).
//! When a Jellyfin music library is available, Music defaults to it and exposes a sleek
//! `Jellyfin | Local` segmented switch. Albums without artwork render deterministic editorial
//! vinyl sleeve artwork instead of generic repeated glyphs. The Music bar hides when nothing
//! is playing or parked, and its volume readout reveals only on hover/drag.

use super::*;
use crate::jellyfin_view::{LibrarySurface, RemoteMusicAlbum, RemoteMusicTrack};
use okp_core::media_lanes::MediaLane;
use okp_core::music_library::{self, MusicAlbum};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

/// Below this window width Music shows one pane at a time.
pub(crate) const MUSIC_NARROW_WIDTH: i32 = 840;
const GRID_PAD: i32 = 16;
const GRID_GAP: i32 = 14;
const HERO_COVER: i32 = 188;
const NARROW_HERO_COVER: i32 = 116;
const QUEUE_WIDTH: i32 = 316;
const BAR_HEIGHT: i32 = 85;
const NAV_HEIGHT: i32 = 44;

use okp_core::shell_layout::{music_grid_columns, music_grid_pane_width};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MusicSource {
    Jellyfin,
    Local,
}

/// What the Music bar and pages show: the loaded album track, or the parked one.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MusicNow {
    pub(crate) path: PathBuf,
    pub(crate) position: f64,
    pub(crate) duration: f64,
    pub(crate) paused: bool,
    /// The track is loaded in the engine (not parked behind a film).
    pub(crate) live: bool,
}

/// Opens Music or Now Playing in the surrounding idle surface.
pub(crate) type MusicNavigator = Rc<dyn Fn(MusicNav)>;

/// The Music queue as listed in the bar's Up Next: items and the current index.
type MusicQueueView = (Vec<PlaylistItem>, Option<usize>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MusicNav {
    Music,
    NowPlaying,
}

#[derive(Clone, Debug, PartialEq)]
struct GridKey {
    source: MusicSource,
    revision: u64,
    query: String,
    selected: Option<String>,
    current: Option<PathBuf>,
    playing: bool,
    columns: i32,
    card: i32,
    has_remote: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct DetailKey {
    source: MusicSource,
    revision: u64,
    selected: Option<String>,
    current: Option<PathBuf>,
    narrow: bool,
    /// Beside the grid the album keeps to a narrow pane.
    beside: bool,
    lone: bool,
    /// Side margin that keeps a lone album to a readable measure.
    side: i32,
    playing: bool,
    tracks_rev: u64,
}

#[derive(Clone, Debug, PartialEq)]
struct NowKey {
    current: Option<PathBuf>,
    revision: u64,
    width: i32,
    height: i32,
    queue: (Vec<PlaylistItem>, Option<usize>),
}

#[derive(Clone)]
enum SelectedAlbum {
    Local(MusicAlbum),
    Remote(RemoteMusicAlbum),
}

impl SelectedAlbum {
    fn id(&self) -> &str {
        match self {
            SelectedAlbum::Local(a) => &a.id,
            SelectedAlbum::Remote(a) => &a.id,
        }
    }
    fn title(&self) -> &str {
        match self {
            SelectedAlbum::Local(a) => &a.title,
            SelectedAlbum::Remote(a) => &a.title,
        }
    }
    fn artist(&self) -> Option<&str> {
        match self {
            SelectedAlbum::Local(a) => a.artist.as_deref(),
            SelectedAlbum::Remote(a) => a.artist.as_deref(),
        }
    }
}

/// Summary of the playing/parked album track for the top bar's now-playing chip.
/// An album the command field found.
#[derive(Clone)]
pub(crate) struct AlbumMatch {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) artist: Option<String>,
    /// The artist and where the album lives.
    pub(crate) detail: String,
    pub(crate) texture: Option<gdk::Texture>,
}

pub(crate) struct MusicChip {
    pub(crate) title: String,
    /// The album's artist and name, empty for a loose file.
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) position: f64,
    pub(crate) duration: f64,
    pub(crate) paused: bool,
    pub(crate) texture: Option<gdk::Texture>,
    pub(crate) key: String,
}

pub(crate) struct MusicSurface {
    window: gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    library: RefCell<Option<std::rc::Weak<LibrarySurface>>>,
    pub(crate) music_page: gtk::Box,
    pub(crate) now_page: gtk::Box,
    pub(crate) bar: gtk::Box,
    grid_pane: gtk::Box,
    grid_host: gtk::Box,
    source_switch: gtk::Box,
    source_jellyfin_btn: gtk::Button,
    source_local_btn: gtk::Button,
    search: gtk::SearchEntry,
    detail_pane: gtk::Box,
    detail_host: gtk::Box,
    now_host: gtk::Box,
    now_body: gtk::Box,
    bar_elapsed: gtk::Label,
    bar_duration: gtk::Label,
    bar_seek: gtk::Scale,
    updating_seek: Rc<Cell<bool>>,
    bar_info: gtk::Button,
    bar_thumb_frame: gtk::Overlay,
    bar_thumb: gtk::Picture,
    bar_thumb_key: RefCell<Option<String>>,
    bar_title: gtk::Label,
    bar_artist: gtk::Label,
    bar_show_album: gtk::Button,
    bar_play: gtk::Button,
    bar_prev: gtk::Button,
    bar_next: gtk::Button,
    bar_speed: gtk::MenuButton,
    pub(crate) volume: VolumeControl,
    queue_button: gtk::ToggleButton,
    bar_queue_label: gtk::Label,
    queue_drawer_revealer: gtk::Revealer,
    queue_drawer_subtitle: gtk::Label,
    queue_drawer_close: gtk::Button,
    queue_list: gtk::ListBox,
    source: Cell<MusicSource>,
    source_user_picked: Cell<bool>,
    /// What the page showed as the albums of Jellyfin went. They come back after every content
    /// policy, and so does the page.
    before_empty: RefCell<Option<(MusicSource, Option<String>)>>,
    albums: RefCell<Vec<MusicAlbum>>,
    local_textures: RefCell<HashMap<String, gdk::Texture>>,
    remote_albums: RefCell<Vec<RemoteMusicAlbum>>,
    remote_textures: RefCell<HashMap<String, gdk::Texture>>,
    remote_covers: RefCell<HashMap<String, gtk::Overlay>>,
    remote_tracks: RefCell<HashMap<String, Vec<RemoteMusicTrack>>>,
    remote_tracks_loading: RefCell<HashSet<String>>,
    /// The open album whose songs the server did not tell.
    remote_tracks_failed: RefCell<Option<(String, &'static str)>>,
    tracks_rev: Cell<u64>,
    revision: Cell<u64>,
    scanning: Cell<bool>,
    scanned: Cell<bool>,
    selected: RefCell<Option<String>>,
    narrow_shows_grid: Cell<bool>,
    /// The library is one album and nothing else: the page is that album, without a grid.
    lone_album: Cell<bool>,
    lone_side: Cell<i32>,
    showing_now: Cell<bool>,
    page_shown: Cell<bool>,
    grid_key: RefCell<Option<GridKey>>,
    detail_key: RefCell<Option<DetailKey>>,
    now_key: RefCell<Option<NowKey>>,
    queue_key: RefCell<Option<MusicQueueView>>,
    now_playing: RefCell<Option<MusicNow>>,
    nav: RefCell<Option<MusicNavigator>>,
    weak_self: RefCell<std::rc::Weak<MusicSurface>>,
}

const TRACKS_FAILED: &str = "Jellyfin did not answer. Press Play to try again.";
const TRACKS_NOT_ASKED: &str = "Press Play to read the songs of this album.";

/// Where the local library lives: `OKP_MUSIC_LIBRARY_DIR`, else the XDG Music folder.
pub(crate) fn music_library_root() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("OKP_MUSIC_LIBRARY_DIR").filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    glib::user_special_dir(glib::UserDirectory::Music)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join("Music")))
}

fn icon_button(icon: &str, tooltip: &str, class: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_has_frame(false);
    button.add_css_class(class);
    button.set_tooltip_text(Some(tooltip));
    button.set_valign(gtk::Align::Center);
    button
}

fn label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class(class);
    label.set_xalign(0.0);
    label.set_ellipsize(pango::EllipsizeMode::End);
    label
}

pub(crate) type SleeveRgb = (f64, f64, f64);
pub(crate) type SleevePalette = (SleeveRgb, SleeveRgb, SleeveRgb);

pub(crate) fn sleeve_palette(title: &str, artist: Option<&str>) -> SleevePalette {
    // 8 curated editorial studio record sleeve tones: (base, secondary, accent_ink).
    const PALETTES: [SleevePalette; 8] = [
        ((0.14, 0.21, 0.32), (0.22, 0.33, 0.48), (0.76, 0.87, 0.99)), // Steel Indigo
        ((0.20, 0.27, 0.24), (0.31, 0.41, 0.36), (0.81, 0.92, 0.85)), // Forest Sage
        ((0.36, 0.19, 0.17), (0.50, 0.27, 0.23), (0.98, 0.84, 0.78)), // Terracotta
        ((0.24, 0.18, 0.29), (0.36, 0.27, 0.44), (0.92, 0.83, 0.98)), // Plum Dusk
        ((0.26, 0.22, 0.19), (0.39, 0.33, 0.28), (0.95, 0.88, 0.79)), // Espresso Sand
        ((0.15, 0.27, 0.29), (0.22, 0.39, 0.42), (0.77, 0.93, 0.94)), // Deep Teal
        ((0.21, 0.22, 0.26), (0.32, 0.34, 0.40), (0.88, 0.90, 0.94)), // Warm Slate
        ((0.32, 0.24, 0.18), (0.45, 0.34, 0.24), (0.97, 0.88, 0.74)), // Amber Leather
    ];
    let mut hasher = DefaultHasher::new();
    title.to_lowercase().hash(&mut hasher);
    artist.unwrap_or("").to_lowercase().hash(&mut hasher);
    let idx = (hasher.finish() as usize) % PALETTES.len();
    PALETTES[idx]
}

pub(crate) fn sleeve_monogram(title: &str) -> String {
    let words: Vec<&str> = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    match words.as_slice() {
        [] => "LP".to_owned(),
        [only] => only.chars().take(2).collect::<String>().to_uppercase(),
        [first, second, ..] => {
            let mut s = String::new();
            if let Some(c) = first.chars().next() {
                s.push(c);
            }
            if let Some(c) = second.chars().next() {
                s.push(c);
            }
            s.to_uppercase()
        }
    }
}

fn editorial_sleeve(title: &str, artist: Option<&str>, size: i32) -> gtk::DrawingArea {
    let (base, sec, ink) = sleeve_palette(title, artist);
    let monogram = sleeve_monogram(title);
    let subtitle = artist.unwrap_or("Album").to_owned();
    let area = gtk::DrawingArea::new();
    area.set_content_width(size);
    area.set_content_height(size);
    area.set_draw_func(move |_area, cr, w, h| {
        let wf = f64::from(w);
        let hf = f64::from(h);
        if wf <= 1.0 || hf <= 1.0 {
            return;
        }
        // Rich matte editorial cover background
        let grad = cairo::LinearGradient::new(0.0, 0.0, wf, hf);
        grad.add_color_stop_rgb(0.0, sec.0, sec.1, sec.2);
        grad.add_color_stop_rgb(1.0, base.0, base.1, base.2);
        let _ = cr.set_source(&grad);
        let _ = cr.paint();

        // Soft geometric vertical sleeve band
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.045);
        cr.rectangle(0.0, 0.0, wf * 0.28, hf);
        let _ = cr.fill();

        // Subtle vinyl disc arc peeking along the bottom-right corner
        let vx = wf * 0.86;
        let vy = hf * 0.78;
        let vr = wf.min(hf) * 0.56;
        cr.arc(vx, vy, vr, 0.0, std::f64::consts::TAU);
        cr.set_source_rgba(0.04, 0.05, 0.07, 0.42);
        let _ = cr.fill();

        cr.set_line_width(0.8);
        for ratio in [0.84, 0.74, 0.64, 0.54] {
            cr.arc(vx, vy, vr * ratio, 0.0, std::f64::consts::TAU);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.09);
            let _ = cr.stroke();
        }
        cr.arc(vx, vy, vr * 0.28, 0.0, std::f64::consts::TAU);
        cr.set_source_rgba(ink.0, ink.1, ink.2, 0.30);
        let _ = cr.fill();
        cr.arc(vx, vy, vr * 0.07, 0.0, std::f64::consts::TAU);
        cr.set_source_rgba(base.0, base.1, base.2, 0.90);
        let _ = cr.fill();

        // Crisp hairline accent rule & editorial monogram
        let pad = (wf * 0.12).max(6.0);
        if wf >= 84.0 {
            cr.set_source_rgba(ink.0, ink.1, ink.2, 0.58);
            cr.set_line_width(1.5);
            cr.move_to(pad, pad + 2.0);
            cr.line_to(pad + wf * 0.18, pad + 2.0);
            let _ = cr.stroke();

            cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
            let font_sz = (wf * 0.29).clamp(18.0, 56.0);
            cr.set_font_size(font_sz);
            cr.set_source_rgba(ink.0, ink.1, ink.2, 0.92);
            if let Ok(ext) = cr.text_extents(&monogram) {
                cr.move_to(pad - ext.x_bearing(), pad + 12.0 - ext.y_bearing());
                let _ = cr.show_text(&monogram);
            }

            if wf >= 120.0 {
                let short: String = subtitle.chars().take(18).collect();
                cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
                cr.set_font_size((wf * 0.072).clamp(9.0, 12.5));
                cr.set_source_rgba(ink.0, ink.1, ink.2, 0.68);
                cr.move_to(pad, hf - pad);
                let _ = cr.show_text(&short);
            }
        } else {
            cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
            cr.set_font_size((wf * 0.36).max(11.0));
            cr.set_source_rgba(ink.0, ink.1, ink.2, 0.92);
            if let Ok(ext) = cr.text_extents(&monogram) {
                cr.move_to(
                    (wf - ext.width()) / 2.0 - ext.x_bearing(),
                    (hf - ext.height()) / 2.0 - ext.y_bearing(),
                );
                let _ = cr.show_text(&monogram);
            }
        }
    });
    area
}

pub(crate) fn rounded_artwork(
    texture: Option<&gdk::Texture>,
    title: &str,
    artist: Option<&str>,
    size: i32,
    class: &str,
) -> gtk::Overlay {
    let frame = gtk::Overlay::new();
    frame.add_css_class(class);
    frame.set_overflow(gtk::Overflow::Hidden);
    frame.set_size_request(size, size);
    frame.set_hexpand(false);
    frame.set_vexpand(false);
    frame.set_halign(gtk::Align::Start);
    frame.set_valign(gtk::Align::Start);
    if let Some(texture) = texture {
        set_cover_texture(&frame, texture);
    } else {
        frame.add_css_class("is-sleeve");
        frame.add_overlay(&editorial_sleeve(title, artist, size));
    }
    frame
}

// An image's intrinsic resolution must never participate in layout, even
// when it arrives after the user has started interacting with the grid.
fn set_cover_texture(frame: &gtk::Overlay, texture: &gdk::Texture) {
    if let Some(previous) = frame.first_child() {
        frame.remove_overlay(&previous);
    }
    frame.remove_css_class("is-sleeve");
    let picture = gtk::Picture::for_paintable(texture);
    picture.set_content_fit(gtk::ContentFit::Cover);
    picture.set_can_target(false);
    frame.add_overlay(&picture);
}

fn load_local_album_texture(album: &MusicAlbum, size: i32) -> Option<gdk::Texture> {
    if let Some(path) = album.cover.as_deref()
        && let Some(tex) = cover_texture(path, size)
    {
        return Some(tex);
    }
    for track in album.tracks.iter().take(3) {
        if let Some(bytes) = okp_core::local_artwork::embedded_picture_bytes(&track.path)
            && let Ok(tex) = gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes))
        {
            return Some(tex);
        }
    }
    None
}

/// The artwork scaled and centre-cropped to a `size` square, so the picture's natural size
/// is the layout's and not the file's.
fn cover_texture(path: &Path, size: i32) -> Option<gdk::Texture> {
    let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_file(path).ok()?;
    let (width, height) = (pixbuf.width(), pixbuf.height());
    if width <= 0 || height <= 0 || size <= 0 {
        return None;
    }
    let target_px = (size * 2).clamp(1, 512);
    let scale = f64::from(target_px) / f64::from(width.min(height));
    let scaled_width = ((f64::from(width) * scale).round() as i32).max(target_px);
    let scaled_height = ((f64::from(height) * scale).round() as i32).max(target_px);
    let scaled = pixbuf.scale_simple(
        scaled_width,
        scaled_height,
        gtk::gdk_pixbuf::InterpType::Bilinear,
    )?;
    let cropped = scaled.new_subpixbuf(
        (scaled_width - target_px) / 2,
        (scaled_height - target_px) / 2,
        target_px,
        target_px,
    );
    Some(gdk::Texture::for_pixbuf(&cropped))
}

fn ambient_backdrop_draw(
    texture: Option<&gdk::Texture>,
    title: &str,
    artist: Option<&str>,
    is_dark: bool,
) -> gtk::Overlay {
    let bg = gtk::Overlay::new();
    bg.set_hexpand(true);
    bg.set_vexpand(true);
    if let Some(tex) = texture {
        let pic = gtk::Picture::for_paintable(tex);
        pic.add_css_class("okp-music-hero-backdrop");
        pic.set_content_fit(gtk::ContentFit::Cover);
        pic.set_can_shrink(true);
        bg.add_overlay(&pic);
    } else {
        let (base, sec, ink) = sleeve_palette(title, artist);
        let wash = gtk::DrawingArea::new();
        wash.set_hexpand(true);
        wash.set_vexpand(true);
        wash.set_draw_func(move |_area, cr, w, h| {
            let wf = f64::from(w);
            let hf = f64::from(h);
            let grad = cairo::RadialGradient::new(
                wf * 0.20,
                hf * 0.38,
                12.0,
                wf * 0.28,
                hf * 0.45,
                wf.max(hf) * 0.72,
            );
            let alpha_top = if is_dark { 0.42 } else { 0.22 };
            grad.add_color_stop_rgba(0.0, sec.0, sec.1, sec.2, alpha_top);
            grad.add_color_stop_rgba(0.55, base.0, base.1, base.2, alpha_top * 0.45);
            grad.add_color_stop_rgba(1.0, ink.0, ink.1, ink.2, 0.0);
            let _ = cr.set_source(&grad);
            let _ = cr.paint();
        });
        bg.set_child(Some(&wash));
    }
    let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
    scrim.add_css_class("okp-music-hero-scrim");
    bg.add_overlay(&scrim);
    bg
}

fn shuffle_glyph(size: i32) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(size);
    area.set_content_height(size);
    area.set_can_target(false);
    area.set_valign(gtk::Align::Center);
    area.set_draw_func(|area, cr, w, h| {
        let c = area.color();
        cr.set_source_rgba(
            f64::from(c.red()),
            f64::from(c.green()),
            f64::from(c.blue()),
            f64::from(c.alpha()),
        );
        let s = f64::min(f64::from(w), f64::from(h)) / 14.0;
        let _ = cr.save();
        cr.scale(s, s);
        cr.set_line_width(1.4);
        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_join(cairo::LineJoin::Round);
        cr.move_to(1.5, 4.0);
        cr.line_to(4.2, 4.0);
        cr.line_to(9.6, 10.0);
        cr.line_to(12.5, 10.0);
        let _ = cr.stroke();
        cr.move_to(1.5, 10.0);
        cr.line_to(4.2, 10.0);
        cr.line_to(6.2, 7.8);
        let _ = cr.stroke();
        cr.move_to(7.8, 6.2);
        cr.line_to(9.6, 4.0);
        cr.line_to(12.5, 4.0);
        let _ = cr.stroke();
        cr.move_to(10.8, 2.5);
        cr.line_to(12.6, 4.0);
        cr.line_to(10.8, 5.5);
        let _ = cr.stroke();
        cr.move_to(10.8, 8.5);
        cr.line_to(12.6, 10.0);
        cr.line_to(10.8, 11.5);
        let _ = cr.stroke();
        let _ = cr.restore();
    });
    area
}

/// Side of the cover in the Music bar.
const BAR_THUMB: i32 = 44;
/// Widest an album page gets when it is the whole Music page.
const LONE_ALBUM_MEASURE: i32 = 1040;

/// Whether Music is one album and nothing else: one local album, no Jellyfin source, and
/// no search in progress.
pub(crate) fn lone_album(local_albums: usize, has_remote: bool, query: &str) -> bool {
    local_albums == 1 && !has_remote && query.trim().is_empty()
}

fn format_total_minutes(total_secs: f64) -> String {
    let mins = (total_secs / 60.0).round() as u64;
    if mins >= 60 {
        format!("{} hr {} min", mins / 60, mins % 60)
    } else {
        format!("{} min", mins.max(1))
    }
}

impl MusicSurface {
    pub(crate) fn new(
        window: &gtk::ApplicationWindow,
        state: Rc<RefCell<PlayerState>>,
    ) -> Rc<Self> {
        let music_page = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        music_page.add_css_class("okp-music-page");
        music_page.set_hexpand(true);
        music_page.set_vexpand(true);

        let grid_pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
        grid_pane.add_css_class("okp-music-grid-pane");
        grid_pane.set_vexpand(true);
        // The selected Music tab already names the page: the pane opens with its controls.
        // Which source the grid lists (hidden until Jellyfin music albums load): two
        // places, named like the Library names them, with the bar's underline on the one
        // in use. Not a segmented switch.
        let source_switch = gtk::Box::new(gtk::Orientation::Horizontal, 18);
        source_switch.add_css_class("okp-music-source-switch");
        source_switch.set_halign(gtk::Align::Start);
        let source_local_btn = gtk::Button::with_label("This computer");
        source_local_btn.add_css_class("okp-view-tab");
        source_local_btn.add_css_class("is-selected");
        source_local_btn.set_has_frame(false);
        let source_jellyfin_btn = gtk::Button::with_label("Jellyfin");
        source_jellyfin_btn.add_css_class("okp-view-tab");
        source_jellyfin_btn.set_has_frame(false);
        source_switch.append(&source_local_btn);
        source_switch.append(&source_jellyfin_btn);
        source_switch.set_visible(false);
        grid_pane.append(&source_switch);

        let search = crate::chrome_icons::chrome_search_entry();
        // Short enough for the narrowest pane; the tooltip says what it matches.
        search.set_placeholder_text(Some("Search music"));
        search.set_tooltip_text(Some("Search albums and artists"));
        search.add_css_class("okp-music-search");
        grid_pane.append(&search);
        let grid_scroller = gtk::ScrolledWindow::new();
        grid_scroller.add_css_class("okp-music-scroller");
        grid_scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
        grid_scroller.set_min_content_height(120);
        grid_scroller.set_vexpand(true);
        let grid_host = gtk::Box::new(gtk::Orientation::Vertical, 0);
        grid_host.add_css_class("okp-music-grid-host");
        grid_scroller.set_child(Some(&grid_host));
        grid_pane.append(&grid_scroller);
        music_page.append(&grid_pane);

        let detail_pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
        detail_pane.add_css_class("okp-music-detail-pane");
        detail_pane.set_hexpand(true);
        detail_pane.set_vexpand(true);
        let detail_scroller = gtk::ScrolledWindow::new();
        detail_scroller.add_css_class("okp-music-scroller");
        detail_scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
        detail_scroller.set_min_content_height(120);
        detail_scroller.set_vexpand(true);
        let detail_host = gtk::Box::new(gtk::Orientation::Vertical, 0);
        detail_scroller.set_child(Some(&detail_host));
        detail_pane.append(&detail_scroller);
        music_page.append(&detail_pane);

        // Now Playing page.
        let now_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        now_page.add_css_class("okp-now-page");
        now_page.set_hexpand(true);
        now_page.set_vexpand(true);
        let now_body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        now_body.set_hexpand(true);
        now_body.set_vexpand(true);
        let now_host = gtk::Box::new(gtk::Orientation::Vertical, 0);
        now_host.set_vexpand(true);
        now_host.set_hexpand(true);
        now_body.append(&now_host);
        now_page.append(&now_body);

        // Music bar (hidden whenever nothing is playing or parked).
        let bar = gtk::Box::new(gtk::Orientation::Vertical, 0);
        bar.add_css_class("okp-music-bar");
        bar.set_size_request(-1, BAR_HEIGHT);
        bar.set_visible(false);
        let seek_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        seek_row.add_css_class("okp-music-seek-row");
        let bar_elapsed = label("0:00", "okp-music-time");
        let bar_seek = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 1.0);
        bar_seek.set_draw_value(false);
        bar_seek.set_hexpand(true);
        bar_seek.add_css_class("okp-music-seek");
        let bar_duration = label("0:00", "okp-music-time");
        bar_duration.set_xalign(1.0);
        seek_row.append(&bar_elapsed);
        seek_row.append(&bar_seek);
        seek_row.append(&bar_duration);
        bar.append(&seek_row);

        let controls_row = gtk::CenterBox::new();
        controls_row.set_size_request(-1, 52);
        controls_row.add_css_class("okp-music-controls-row");
        let start_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        start_box.set_valign(gtk::Align::Center);
        let bar_info = gtk::Button::new();
        bar_info.set_has_frame(false);
        bar_info.add_css_class("okp-music-now-button");
        bar_info.set_tooltip_text(Some("Now Playing"));
        let info_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let bar_thumb_frame = gtk::Overlay::new();
        bar_thumb_frame.add_css_class("okp-music-bar-thumb");
        bar_thumb_frame.set_overflow(gtk::Overflow::Hidden);
        bar_thumb_frame.set_size_request(BAR_THUMB, BAR_THUMB);
        bar_thumb_frame.set_valign(gtk::Align::Center);
        let bar_thumb = gtk::Picture::new();
        bar_thumb.set_content_fit(gtk::ContentFit::Cover);
        bar_thumb.set_can_shrink(true);
        bar_thumb_frame.add_overlay(&bar_thumb);
        bar_thumb_frame.set_measure_overlay(&bar_thumb, false);
        info_box.append(&bar_thumb_frame);
        let info_text = gtk::Box::new(gtk::Orientation::Vertical, 1);
        info_text.set_valign(gtk::Align::Center);
        let bar_title = label("", "okp-music-bar-title");
        bar_title.set_max_width_chars(24);
        // A narrow bar gives the title a second line before it gives up letters.
        bar_title.set_wrap_mode(pango::WrapMode::WordChar);
        bar_title.set_lines(2);
        let bar_artist = label("", "okp-music-bar-artist");
        bar_artist.set_max_width_chars(24);
        info_text.append(&bar_title);
        info_text.append(&bar_artist);
        info_box.append(&info_text);
        bar_info.set_child(Some(&info_box));
        start_box.append(&bar_info);
        let bar_show_album = gtk::Button::new();
        bar_show_album.set_has_frame(false);
        bar_show_album.add_css_class("okp-music-show-album");
        let show_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let show_icon = gtk::Image::from_icon_name("okp-audio-x-generic-symbolic");
        show_icon.set_pixel_size(14);
        show_box.append(&show_icon);
        show_box.append(&gtk::Label::new(Some("Show album")));
        bar_show_album.set_child(Some(&show_box));
        bar_show_album.set_visible(false);
        start_box.append(&bar_show_album);
        controls_row.set_start_widget(Some(&start_box));

        let center = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        center.set_valign(gtk::Align::Center);
        let bar_prev = icon_button(
            "okp-media-skip-backward-symbolic",
            "Previous",
            "okp-music-step",
        );
        let bar_play = icon_button(
            "okp-media-playback-start-symbolic",
            "Play",
            "okp-music-play",
        );
        bar_play.set_size_request(40, 40);
        let bar_next = icon_button("okp-media-skip-forward-symbolic", "Next", "okp-music-step");
        center.append(&bar_prev);
        center.append(&bar_play);
        center.append(&bar_next);
        controls_row.set_center_widget(Some(&center));

        let end = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        end.set_valign(gtk::Align::Center);
        let bar_speed = gtk::MenuButton::builder().label("1×").build();
        bar_speed.add_css_class("okp-music-speed");
        bar_speed.set_has_frame(false);
        bar_speed.set_valign(gtk::Align::Center);
        bar_speed.set_tooltip_text(Some("Playback speed"));
        let bar_speed_popover = gtk::Popover::new();
        crate::prepare_track_popover(&bar_speed_popover, crate::PlayerPopoverKind::Speed);
        bar_speed.set_popover(Some(&bar_speed_popover));
        {
            let speed_state = Rc::clone(&state);
            bar_speed_popover.connect_show(move |popover| {
                crate::populate_speed_popover(popover, Rc::clone(&speed_state));
            });
        }
        let volume = VolumeControl::new(Rc::clone(&state), Rc::new(Cell::new(false)));
        let queue_button = gtk::ToggleButton::new();
        queue_button.add_css_class("okp-music-queue-button");
        queue_button.set_has_frame(false);
        queue_button.set_tooltip_text(Some("Up Next"));
        let queue_box = gtk::Box::new(gtk::Orientation::Horizontal, 7);
        let queue_icon = gtk::Image::from_icon_name("okp-view-list-symbolic");
        queue_icon.set_pixel_size(15);
        let bar_queue_label = gtk::Label::new(Some("Up Next"));
        queue_box.append(&queue_icon);
        queue_box.append(&bar_queue_label);
        queue_button.set_child(Some(&queue_box));

        let queue_drawer_revealer = gtk::Revealer::new();
        queue_drawer_revealer.set_transition_type(gtk::RevealerTransitionType::SlideLeft);
        queue_drawer_revealer.set_transition_duration(180);
        queue_drawer_revealer.set_reveal_child(false);
        queue_drawer_revealer.set_visible(false);
        queue_drawer_revealer.set_vexpand(true);

        let queue_drawer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        queue_drawer.add_css_class("okp-music-queue-drawer");
        queue_drawer.set_size_request(QUEUE_WIDTH, -1);
        queue_drawer.set_vexpand(true);

        let drawer_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        drawer_header.add_css_class("okp-music-queue-header");
        let drawer_titles = gtk::Box::new(gtk::Orientation::Vertical, 2);
        drawer_titles.set_hexpand(true);
        let drawer_heading = label("Up Next", "okp-music-queue-heading");
        let queue_drawer_subtitle = label("Nothing queued", "okp-music-queue-subtitle");
        drawer_titles.append(&drawer_heading);
        drawer_titles.append(&queue_drawer_subtitle);
        drawer_header.append(&drawer_titles);
        let queue_drawer_close = icon_button(
            "okp-window-close-symbolic",
            "Close Up Next",
            "okp-music-step",
        );
        drawer_header.append(&queue_drawer_close);
        queue_drawer.append(&drawer_header);

        let queue_scroller = gtk::ScrolledWindow::new();
        queue_scroller.add_css_class("okp-music-scroller");
        queue_scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
        queue_scroller.set_vexpand(true);
        let queue_list = gtk::ListBox::new();
        queue_list.add_css_class("okp-music-queue-list");
        queue_list.set_selection_mode(gtk::SelectionMode::None);
        queue_scroller.set_child(Some(&queue_list));
        queue_drawer.append(&queue_scroller);
        queue_drawer_revealer.set_child(Some(&queue_drawer));
        music_page.append(&queue_drawer_revealer);

        end.append(&bar_speed);
        end.append(volume.widget());
        end.append(&queue_button);
        controls_row.set_end_widget(Some(&end));
        bar.append(&controls_row);

        let surface = Rc::new(Self {
            window: window.clone(),
            state,
            library: RefCell::new(None),
            music_page,
            now_page,
            bar,
            grid_pane,
            grid_host,
            source_switch,
            source_jellyfin_btn,
            source_local_btn,
            search,
            detail_pane,
            detail_host,
            now_host,
            now_body,
            bar_elapsed,
            bar_duration,
            bar_seek,
            updating_seek: Rc::new(Cell::new(false)),
            bar_info,
            bar_thumb_frame,
            bar_thumb,
            bar_thumb_key: RefCell::new(None),
            bar_title,
            bar_artist,
            bar_show_album,
            bar_play,
            bar_prev,
            bar_next,
            bar_speed,
            volume,
            queue_button,
            bar_queue_label,
            queue_drawer_revealer,
            queue_drawer_subtitle,
            queue_drawer_close,
            queue_list,
            source: Cell::new(MusicSource::Local),
            source_user_picked: Cell::new(false),
            before_empty: RefCell::new(None),
            albums: RefCell::new(Vec::new()),
            local_textures: RefCell::new(HashMap::new()),
            remote_albums: RefCell::new(Vec::new()),
            remote_textures: RefCell::new(HashMap::new()),
            remote_covers: RefCell::new(HashMap::new()),
            remote_tracks: RefCell::new(HashMap::new()),
            remote_tracks_loading: RefCell::new(HashSet::new()),
            remote_tracks_failed: RefCell::new(None),
            tracks_rev: Cell::new(0),
            revision: Cell::new(0),
            scanning: Cell::new(false),
            scanned: Cell::new(false),
            selected: RefCell::new(None),
            narrow_shows_grid: Cell::new(false),
            lone_album: Cell::new(false),
            lone_side: Cell::new(0),
            showing_now: Cell::new(false),
            page_shown: Cell::new(false),
            grid_key: RefCell::new(None),
            detail_key: RefCell::new(None),
            now_key: RefCell::new(None),
            queue_key: RefCell::new(None),
            now_playing: RefCell::new(None),
            nav: RefCell::new(None),
            weak_self: RefCell::new(std::rc::Weak::new()),
        });
        *surface.weak_self.borrow_mut() = Rc::downgrade(&surface);
        surface.connect_bar();
        surface
    }

    fn me(&self) -> Option<Rc<Self>> {
        self.weak_self.borrow().upgrade()
    }

    pub(crate) fn set_nav(&self, nav: MusicNavigator) {
        *self.nav.borrow_mut() = Some(nav);
    }

    pub(crate) fn set_library(&self, library: &Rc<LibrarySurface>) {
        *self.library.borrow_mut() = Some(Rc::downgrade(library));
    }

    pub(crate) fn set_remote_albums(
        &self,
        albums: Vec<RemoteMusicAlbum>,
        textures: HashMap<String, gdk::Texture>,
    ) {
        let had_remote = !self.remote_albums.borrow().is_empty();
        let has_remote = !albums.is_empty();
        let changed = *self.remote_albums.borrow() != albums;
        let previous = self.remote_textures.replace(textures);
        if !changed {
            let textures = self.remote_textures.borrow();
            let cards = self.remote_covers.borrow();
            for (id, texture) in textures
                .iter()
                .filter(|(id, tex)| previous.get(*id) != Some(*tex))
            {
                if let Some(frame) = cards.get(id) {
                    set_cover_texture(frame, texture);
                }
                if self
                    .detail_key
                    .borrow()
                    .as_ref()
                    .and_then(|key| key.selected.as_ref())
                    == Some(id)
                {
                    self.detail_key.borrow_mut().take();
                }
                if self
                    .now_playing
                    .borrow()
                    .as_ref()
                    .and_then(|now| {
                        okp_core::jellyfin::queued_music_album(&now.path.to_string_lossy())
                    })
                    .as_ref()
                    == Some(id)
                {
                    self.now_key.borrow_mut().take();
                    self.bar_thumb_key.borrow_mut().take();
                }
            }
            drop(cards);
            drop(textures);
            self.update();
            return;
        }
        let shown = {
            let page = self.detail_key.borrow();
            page.as_ref().and_then(|key| key.selected.clone())
        };
        let before = self.remote_albums.replace(albums);
        {
            // The client plays only what it has listed since a library was refused.
            // Track grants belong to a library, even when another one lists the same album.
            let current = self.remote_albums.borrow();
            let known = |id: &String| {
                let previous = before.iter().find(|album| album.id == *id);
                previous.is_some_and(|old| {
                    current
                        .iter()
                        .any(|a| a.id == *id && a.root_id == old.root_id)
                })
            };
            self.remote_tracks.borrow_mut().retain(|id, _| known(id));
            self.remote_tracks_failed
                .borrow_mut()
                .take_if(|(id, _)| !known(id));
        }
        if has_remote && !had_remote {
            // An album that the viewer opened on Local meanwhile stays.
            let album = match self.before_empty.take() {
                Some((source, album)) => (source == MusicSource::Jellyfin
                    && self.selected.borrow().is_none())
                .then_some(album),
                None => (!self.source_user_picked.get()).then_some(None),
            };
            if let Some(album) = album {
                self.source.set(MusicSource::Jellyfin);
                self.selected.replace(album);
                self.sync_source_buttons();
            }
        }
        // A new content policy lists the albums anew, and the client plays only from what it has
        // listed since.
        if has_remote != had_remote {
            self.remote_tracks.borrow_mut().clear();
            self.remote_tracks_loading.borrow_mut().clear();
            self.remote_tracks_failed.take();
            self.bar_thumb_key.borrow_mut().take();
            self.queue_key.borrow_mut().take();
        }
        if !has_remote && had_remote {
            let (source, album) = (self.source.get(), self.selected.borrow().clone());
            self.before_empty.replace(Some((source, album)));
        }
        if !has_remote && self.source.get() == MusicSource::Jellyfin {
            self.selected.borrow_mut().take();
            self.source.set(MusicSource::Local);
            self.sync_source_buttons();
        }
        // The open album was refused, and another one takes its place. Nobody chose that, and it may
        // be refused as well: only the viewer asks for its songs.
        let listed = |id: &String| self.remote_albums.borrow().iter().any(|a| a.id == *id);
        if has_remote
            && shown.is_some_and(|id| before.iter().any(|album| album.id == id) && !listed(&id))
            && let Some(SelectedAlbum::Remote(next)) = self.selected_album(None)
            && !self.remote_tracks.borrow().contains_key(&next.id)
        {
            self.remote_tracks_failed
                .replace(Some((next.id, TRACKS_NOT_ASKED)));
        }
        self.source_switch.set_visible(has_remote);
        self.revision.set(self.revision.get() + 1);
        self.update();
    }

    #[cfg(test)]
    pub(crate) fn pick_source(&self, jellyfin: bool) {
        if jellyfin {
            self.source_jellyfin_btn.emit_clicked();
        } else {
            self.source_local_btn.emit_clicked();
        }
    }

    /// As if no album had been read yet.
    #[cfg(test)]
    pub(crate) fn forget_tracks(&self) {
        self.remote_tracks.borrow_mut().clear();
        self.remote_tracks_loading.borrow_mut().clear();
    }

    /// The songs of an album that is not open arrive, or do not.
    #[cfg(test)]
    pub(crate) fn another_album_is_answered(&self, read: bool) {
        self.take_remote_tracks("another".to_owned(), read.then(Vec::new));
    }

    /// Every text of the open album.
    #[cfg(test)]
    pub(crate) fn detail_text(&self) -> Vec<String> {
        Self::texts(self.detail_host.upcast_ref())
    }

    #[cfg(test)]
    pub(crate) fn click_next(&self) {
        self.bar_next.emit_clicked();
    }

    /// Click the song `index` in the Up Next drawer, which has headings between them.
    #[cfg(test)]
    pub(crate) fn click_in_queue(&self, index: usize) {
        let rows = (0..).map_while(|row| self.queue_list.row_at_index(row));
        let mut songs = rows.filter_map(|row| row.child()?.downcast::<gtk::Button>().ok());
        songs
            .nth(index)
            .expect("a song of the queue")
            .emit_clicked();
    }

    /// Every text of the Up Next drawer.
    #[cfg(test)]
    pub(crate) fn queue_text(&self) -> Vec<String> {
        Self::texts(self.queue_list.upcast_ref())
    }

    #[cfg(test)]
    fn texts(widget: &gtk::Widget) -> Vec<String> {
        fn collect(widget: &gtk::Widget, texts: &mut Vec<String>) {
            if let Some(label) = widget.downcast_ref::<gtk::Label>() {
                texts.push(label.text().to_string());
            }
            let mut child = widget.first_child();
            while let Some(next) = child {
                collect(&next, texts);
                child = next.next_sibling();
            }
        }
        let mut texts = Vec::new();
        collect(widget, &mut texts);
        texts
    }

    #[cfg(test)]
    pub(crate) fn open_album(&self) -> Option<String> {
        self.selected.borrow().clone()
    }

    #[cfg(test)]
    pub(crate) fn shows_jellyfin(&self) -> bool {
        self.source.get() == MusicSource::Jellyfin
    }

    fn sync_source_buttons(&self) {
        if self.source.get() == MusicSource::Jellyfin {
            self.source_jellyfin_btn.add_css_class("is-selected");
            self.source_local_btn.remove_css_class("is-selected");
        } else {
            self.source_local_btn.add_css_class("is-selected");
            self.source_jellyfin_btn.remove_css_class("is-selected");
        }
    }

    fn navigate(&self, target: MusicNav) {
        let nav = self.nav.borrow().clone();
        if let Some(nav) = nav {
            nav(target);
        }
    }

    fn connect_bar(&self) {
        let Some(me) = self.me() else { return };
        {
            let me = Rc::clone(&me);
            self.source_jellyfin_btn.connect_clicked(move |_| {
                if !me.remote_albums.borrow().is_empty() {
                    me.source_user_picked.set(true);
                    me.source.set(MusicSource::Jellyfin);
                    me.selected.borrow_mut().take();
                    me.sync_source_buttons();
                    me.render();
                }
            });
        }
        {
            let me = Rc::clone(&me);
            self.source_local_btn.connect_clicked(move |_| {
                me.source_user_picked.set(true);
                if me.remote_albums.borrow().is_empty() {
                    me.before_empty.replace(Some((MusicSource::Local, None)));
                }
                me.source.set(MusicSource::Local);
                me.selected.borrow_mut().take();
                me.sync_source_buttons();
                me.render();
            });
        }
        {
            let me = Rc::clone(&me);
            self.bar_info
                .connect_clicked(move |_| me.navigate(MusicNav::NowPlaying));
        }
        {
            let me = Rc::clone(&me);
            self.bar_show_album
                .connect_clicked(move |_| me.show_current_album());
        }
        {
            let me = Rc::clone(&me);
            self.bar_play.connect_clicked(move |_| {
                crate::music_lane::toggle_music(&me.state);
                me.refresh_after_action();
            });
        }
        {
            let me = Rc::clone(&me);
            self.bar_prev.connect_clicked(move |_| {
                crate::music_lane::step_music(&me.state, -1);
                me.refresh_after_action();
            });
        }
        {
            let me = Rc::clone(&me);
            self.bar_next.connect_clicked(move |_| {
                crate::music_lane::step_music(&me.state, 1);
                me.refresh_after_action();
            });
        }
        {
            let me = Rc::clone(&me);
            self.bar_seek.connect_change_value(move |_, _, value| {
                if !me.updating_seek.get() && crate::music_lane::music_is_loaded(&me.state) {
                    crate::playback::seek_absolute(&me.state, value);
                }
                glib::Propagation::Proceed
            });
        }
        {
            let me = Rc::clone(&me);
            self.queue_button.connect_toggled(move |button| {
                let open = button.is_active();
                me.sync_queue_drawer_dock();
                me.queue_drawer_revealer.set_visible(open);
                me.queue_drawer_revealer.set_reveal_child(open);
                // The covers make the room for it, or take it back.
                me.render();
            });
        }
        {
            let queue_button = self.queue_button.clone();
            self.queue_drawer_close.connect_clicked(move |_| {
                queue_button.set_active(false);
            });
        }
        {
            let me = Rc::clone(&me);
            self.search.connect_search_changed(move |_| me.render());
        }
    }

    fn refresh_after_action(&self) {
        self.update();
    }

    /// Read the library (again) in the background; the grid follows when it finishes.
    pub(crate) fn rescan(&self) {
        if self.scanning.replace(true) {
            return;
        }
        let Some(root) = music_library_root() else {
            self.scanning.set(false);
            self.scanned.set(true);
            return;
        };
        let Some(me) = self.me() else { return };
        glib::spawn_future_local(async move {
            let (albums, textures) = gtk::gio::spawn_blocking(move || {
                let albums = music_library::scan_library(&root);
                let mut art_paths = HashMap::new();
                for album in &albums {
                    if let Some(cover) = album.cover.as_ref() {
                        art_paths.insert(album.id.clone(), (Some(cover.clone()), None));
                    } else if let Some(track) = album.tracks.first()
                        && let Some(bytes) =
                            okp_core::local_artwork::embedded_picture_bytes(&track.path)
                    {
                        art_paths.insert(album.id.clone(), (None, Some(bytes)));
                    }
                }
                (albums, art_paths)
            })
            .await
            .unwrap_or_default();
            let mut decoded = HashMap::new();
            for (id, (path_opt, bytes_opt)) in textures {
                if let Some(path) = path_opt
                    && let Some(tex) = cover_texture(&path, HERO_COVER)
                {
                    decoded.insert(id, tex);
                } else if let Some(bytes) = bytes_opt
                    && let Ok(tex) = gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes))
                {
                    decoded.insert(id, tex);
                }
            }
            me.scanning.set(false);
            me.scanned.set(true);
            if *me.albums.borrow() != albums || me.local_textures.borrow().len() != decoded.len() {
                *me.albums.borrow_mut() = albums;
                *me.local_textures.borrow_mut() = decoded;
                me.revision.set(me.revision.get() + 1);
            }
            me.update();
        });
    }

    /// Read the library now, on this thread (startup scenes need it before the first frame).
    pub(crate) fn scan_now(&self) {
        if let Some(root) = music_library_root() {
            let albums = music_library::scan_library(&root);
            let mut decoded = HashMap::new();
            for album in &albums {
                if let Some(tex) = load_local_album_texture(album, HERO_COVER) {
                    decoded.insert(album.id.clone(), tex);
                }
            }
            *self.albums.borrow_mut() = albums;
            *self.local_textures.borrow_mut() = decoded;
            self.revision.set(self.revision.get() + 1);
        }
        self.scanned.set(true);
    }

    pub(crate) fn album(&self, title: &str) -> Option<MusicAlbum> {
        self.albums
            .borrow()
            .iter()
            .find(|album| album.title == title)
            .cloned()
    }

    /// Albums found in the Music folder so far.
    pub(crate) fn local_album_count(&self) -> usize {
        self.albums.borrow().len()
    }

    pub(crate) fn first_album(&self) -> Option<MusicAlbum> {
        self.albums.borrow().first().cloned()
    }

    pub(crate) fn set_showing_now(&self, now: bool) {
        self.showing_now.set(now);
        self.sync_queue_drawer_dock();
        self.update();
    }

    pub(crate) fn set_page_shown(&self, shown: bool) {
        if self.page_shown.replace(shown) != shown {
            self.update_bar(self.now_playing.borrow().as_ref());
            let library = self.library.borrow().as_ref().and_then(|w| w.upgrade());
            if let Some(library) = library.filter(|_| shown) {
                library.read_rest_of_albums();
            }
            if shown && self.remote_tracks_failed.take().is_some() {
                self.tracks_rev.set(self.tracks_rev.get() + 1); // draws it, and so asks
            }
        }
    }

    pub(crate) fn set_queue_open(&self, open: bool) {
        self.queue_button.set_active(open);
    }

    fn sync_queue_drawer_dock(&self) {
        let target = if self.showing_now.get() {
            &self.now_body
        } else {
            &self.music_page
        };
        if self.queue_drawer_revealer.parent().as_ref() != Some(target.upcast_ref::<gtk::Widget>())
        {
            if let Some(parent) = self.queue_drawer_revealer.parent()
                && let Ok(parent_box) = parent.downcast::<gtk::Box>()
            {
                parent_box.remove(&self.queue_drawer_revealer);
            }
            target.append(&self.queue_drawer_revealer);
        }
    }

    /// Show the album of the playing track in the Music page.
    fn show_current_album(&self) {
        let current = self
            .now_playing
            .borrow()
            .as_ref()
            .map(|now| now.path.clone());
        if let Some(id) = current
            .as_ref()
            .and_then(|path| okp_core::jellyfin::queued_music_album(&path.to_string_lossy()))
        {
            self.source.set(MusicSource::Jellyfin);
            self.sync_source_buttons();
            *self.selected.borrow_mut() = Some(id);
        } else if let Some(path) = current
            && let Some((album, _)) = music_library::locate_track(&self.albums.borrow(), &path)
        {
            self.source.set(MusicSource::Local);
            self.sync_source_buttons();
            *self.selected.borrow_mut() = Some(album.id.clone());
        }
        self.narrow_shows_grid.set(false);
        self.navigate(MusicNav::Music);
    }

    fn window_size(&self) -> (i32, i32) {
        let width = if self.window.width() > 0 {
            self.window.width()
        } else {
            self.window.default_width()
        };
        let height = if self.window.height() > 0 {
            self.window.height()
        } else {
            self.window.default_height()
        };
        (width.max(1), height.max(1))
    }

    fn compute_now(&self) -> Option<MusicNow> {
        let state = self.state.borrow();
        let music_loaded = state.lanes.is_loaded()
            && state.lanes.active() == MediaLane::Music
            && crate::playback::has_loaded_media_state(&state);
        if music_loaded {
            let path = state
                .current_file
                .clone()
                .or_else(|| state.current_url.as_ref().map(PathBuf::from))?;
            let playback = state.mpv.as_ref().map(Mpv::observed_playback_state);
            return Some(MusicNow {
                path,
                position: playback.and_then(|p| p.time_pos).unwrap_or(0.0).max(0.0),
                duration: playback.and_then(|p| p.duration).unwrap_or(0.0).max(0.0),
                paused: playback.is_some_and(|p| p.paused),
                live: true,
            });
        }
        let parked = state
            .lanes
            .parked()
            .filter(|parked| parked.lane == MediaLane::Music)?;
        let path = match parked.queue.list().current()?.clone() {
            PlaylistItem::Local(path) => path,
            PlaylistItem::Url(url) => PathBuf::from(url),
        };
        let duration = music_library::locate_track(&self.albums.borrow(), &path)
            .and_then(|(album, index)| album.tracks[index].duration)
            .unwrap_or(0.0);
        Some(MusicNow {
            path,
            position: parked.position,
            duration,
            paused: true,
            live: false,
        })
    }

    fn is_dark(&self) -> bool {
        self.window.has_css_class("is-dark")
            || self
                .music_page
                .root()
                .is_some_and(|r| r.first_child().is_some_and(|c| c.has_css_class("is-dark")))
    }

    /// Follow the engine and lanes: bar readouts, highlights, pages. Called from the poll.
    pub(crate) fn update(&self) {
        if !self.scanned.get() && !self.scanning.get() {
            self.rescan();
        }
        let now = self.compute_now();
        *self.now_playing.borrow_mut() = now.clone();
        self.update_bar(now.as_ref());
        self.render();
    }

    /// Summary of the currently playing or parked album track for the top bar's now-playing chip.
    pub(crate) fn chip(&self) -> Option<MusicChip> {
        let now = self.now_playing.borrow().clone()?;
        let located = music_library::locate_track(&self.albums.borrow(), &now.path)
            .map(|(album, index)| (album.clone(), index));
        let (title, artist, album_name, texture, key) = match &located {
            Some((album, index)) => (
                album.tracks[*index].title.clone(),
                album.artist.clone().unwrap_or_default(),
                album.title.clone(),
                self.local_textures.borrow().get(&album.id).cloned(),
                format!("local:{}", album.id),
            ),
            None => {
                let raw = now.path.to_string_lossy().into_owned();
                if let Some((title, artist, tex)) = self.remote_meta(&raw)
                    && raw.starts_with("okpjellyfin://")
                {
                    let dp_title = okp_core::jellyfin::direct_play_title(&raw)
                        .unwrap_or_else(|| title.clone());
                    (dp_title, artist, title, tex, format!("remote:{raw}"))
                } else {
                    (
                        crate::music_lane::display_title(
                            &now.path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                        ),
                        String::new(),
                        String::new(),
                        None,
                        format!("file:{raw}"),
                    )
                }
            }
        };
        let duration = if now.duration > 0.0 {
            now.duration
        } else {
            located
                .as_ref()
                .and_then(|(album, index)| album.tracks[*index].duration)
                .unwrap_or(0.0)
        };
        Some(MusicChip {
            title,
            artist,
            album: album_name,
            position: now.position,
            duration,
            paused: !now.live || now.paused,
            texture,
            key,
        })
    }

    /// Matching local and Jellyfin albums for the top-bar command field.
    pub(crate) fn search_albums(&self, query: &str, limit: usize) -> Vec<AlbumMatch> {
        let local = self.albums.borrow();
        let remote = self.remote_albums.borrow();
        let local_textures = self.local_textures.borrow();
        let remote_textures = self.remote_textures.borrow();
        let mut entries: Vec<(AlbumMatch, String)> = Vec::with_capacity(local.len() + remote.len());
        for (albums, source) in [(true, "On this computer"), (false, "Jellyfin")] {
            let listed: Vec<(&str, &str, Option<&str>)> = if albums {
                local
                    .iter()
                    .map(|a| (a.id.as_str(), a.title.as_str(), a.artist.as_deref()))
                    .collect()
            } else {
                remote
                    .iter()
                    .map(|a| (a.id.as_str(), a.title.as_str(), a.artist.as_deref()))
                    .collect()
            };
            for (id, title, artist) in listed {
                let texture = if albums {
                    local_textures.get(id).cloned()
                } else {
                    remote_textures.get(id).cloned()
                };
                let by = artist.unwrap_or("Album");
                entries.push((
                    AlbumMatch {
                        id: id.to_owned(),
                        title: title.to_owned(),
                        artist: artist.map(str::to_owned),
                        detail: format!("{by}  ·  {source}"),
                        texture,
                    },
                    format!("{title} {}", artist.unwrap_or_default()),
                ));
            }
        }
        let haystack: Vec<&str> = entries.iter().map(|(_, text)| text.as_str()).collect();
        okp_core::command_field::search(query, haystack, limit)
            .into_iter()
            .map(|index| entries[index].0.clone())
            .collect()
    }

    /// Select an album by id from the top-bar command field.
    pub(crate) fn open_album_by_id(&self, id: &str) {
        if self.remote_albums.borrow().iter().any(|a| a.id == id) {
            self.source.set(MusicSource::Jellyfin);
        } else if self.albums.borrow().iter().any(|a| a.id == id) {
            self.source.set(MusicSource::Local);
        }
        *self.selected.borrow_mut() = Some(id.to_owned());
        self.narrow_shows_grid.set(false);
        self.render();
    }

    fn update_bar(&self, now: Option<&MusicNow>) {
        // Hide the entire bottom bar when nothing is playing/parked or on non-Music pages.
        let Some(now) = now else {
            self.bar.set_visible(false);
            self.update_queue(); // an open drawer names nothing that is gone
            return;
        };
        self.bar.set_visible(self.page_shown.get());
        let (width, _) = self.window_size();
        let narrow = width < MUSIC_NARROW_WIDTH;
        let showing_now = self.showing_now.get();
        let located = music_library::locate_track(&self.albums.borrow(), &now.path)
            .map(|(album, index)| (album.clone(), index));
        let (title, artist, album_name, texture, key) = match &located {
            Some((album, index)) => (
                album.tracks[*index].title.clone(),
                album.artist.clone().unwrap_or_default(),
                album.title.clone(),
                self.local_textures.borrow().get(&album.id).cloned(),
                format!("local:{}", album.id),
            ),
            None => {
                let raw = now.path.to_string_lossy().into_owned();
                if let Some((title, artist, tex)) = self.remote_meta(&raw)
                    && raw.starts_with("okpjellyfin://")
                {
                    let dp_title = okp_core::jellyfin::direct_play_title(&raw)
                        .unwrap_or_else(|| title.clone());
                    (dp_title, artist, title, tex, format!("remote:{raw}"))
                } else {
                    (
                        crate::music_lane::display_title(
                            &now.path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                        ),
                        String::new(),
                        String::new(),
                        None,
                        format!("file:{raw}"),
                    )
                }
            }
        };
        self.bar_title.set_text(&title);
        self.bar_artist.set_text(&artist);
        self.bar_artist.set_visible(!artist.is_empty());
        // The cover, or the sleeve Music draws for an album whose files carry none: the
        // bar never names a track without showing which album it is from.
        let has_art = texture.is_some() || !album_name.is_empty();
        if self.bar_thumb_key.borrow().as_deref() != Some(key.as_str()) {
            self.bar_thumb.set_paintable(texture.as_ref());
            self.bar_thumb.set_visible(texture.is_some());
            let sleeve = (texture.is_none() && !album_name.is_empty()).then(|| {
                editorial_sleeve(
                    &album_name,
                    (!artist.is_empty()).then_some(artist.as_str()),
                    BAR_THUMB,
                )
            });
            self.bar_thumb_frame.set_child(sleeve.as_ref());
            *self.bar_thumb_key.borrow_mut() = Some(key);
        }
        self.bar_info.set_visible(!showing_now);
        self.bar_show_album.set_visible(showing_now);
        self.bar_thumb_frame.set_visible(has_art);
        // Narrow: the title wraps onto a second line instead of losing letters, and the
        // volume slider and the "Up Next" label make room for it.
        self.bar_title.set_wrap(narrow);
        self.bar_title
            .set_max_width_chars(if narrow { 16 } else { 24 });
        self.bar_artist
            .set_max_width_chars(if narrow { 16 } else { 24 });
        self.bar_queue_label.set_visible(!narrow);
        self.volume.set_slider_visible(!narrow);
        if narrow {
            self.bar.add_css_class("is-narrow");
        } else {
            self.bar.remove_css_class("is-narrow");
        }

        let duration = if now.duration > 0.0 {
            now.duration
        } else {
            located
                .as_ref()
                .and_then(|(album, index)| album.tracks[*index].duration)
                .unwrap_or(0.0)
        };
        self.bar_elapsed.set_text(&music_library::format_clock(
            now.position.min(duration.max(now.position)),
        ));
        self.bar_duration
            .set_text(&music_library::format_clock(duration));
        self.updating_seek.set(true);
        self.bar_seek.set_range(0.0, duration.max(1.0));
        self.bar_seek.set_value(now.position);
        self.updating_seek.set(false);
        self.bar_seek.set_sensitive(now.live);
        let playing = now.live && !now.paused;
        self.bar_play.set_icon_name(if playing {
            "okp-media-playback-pause-symbolic"
        } else {
            "okp-media-playback-start-symbolic"
        });
        self.bar_play
            .set_tooltip_text(Some(if playing { "Pause" } else { "Play" }));
        self.bar_prev.set_sensitive(true);
        self.bar_next.set_sensitive(true);
        self.bar_play.set_sensitive(true);

        let (volume, speed) = {
            let state = self.state.borrow();
            let observed = state.mpv.as_ref().map(|mpv| mpv.observed_playback_state());
            let volume = observed
                .and_then(|s| s.volume)
                .unwrap_or_else(|| state.settings.volume());
            let speed = state
                .pending_speed
                .or_else(|| observed.and_then(|s| s.speed))
                .filter(|s| s.is_finite() && *s > 0.0)
                .unwrap_or(1.0);
            (volume, speed)
        };
        self.bar_speed
            .set_label(&crate::controls::format_osc_speed(speed));
        self.bar_speed.set_sensitive(now.live);
        self.volume.sync_level(volume);
        self.update_queue();
    }

    fn remote_meta(&self, url: &str) -> Option<(String, String, Option<gdk::Texture>)> {
        let id = okp_core::jellyfin::queued_music_album(url)?;
        let albums = self.remote_albums.borrow();
        let album = albums.iter().find(|a| a.id == id)?;
        Some((
            album.title.clone(),
            album.artist.clone().unwrap_or_default(),
            self.remote_textures.borrow().get(&id).cloned(),
        ))
    }

    fn update_queue(&self) {
        let queue = crate::music_lane::music_queue(&self.state.borrow());
        if self.queue_key.borrow().as_ref() == Some(&queue) {
            return;
        }
        *self.queue_key.borrow_mut() = Some(queue.clone());
        while let Some(child) = self.queue_list.first_child() {
            self.queue_list.remove(&child);
        }
        let (items, current) = queue;
        let albums = self.albums.borrow();
        let active_album_title =
            current
                .and_then(|idx| items.get(idx))
                .and_then(|item| match item {
                    PlaylistItem::Local(path) => music_library::locate_track(&albums, path)
                        .map(|(album, _)| album.title.clone()),
                    PlaylistItem::Url(_) => None,
                });
        let subtitle = match (&active_album_title, current, items.len()) {
            (Some(album), Some(idx), total) if total > 0 => {
                format!("{album} · {} of {total}", idx + 1)
            }
            (_, Some(idx), total) if total > 0 => format!("Track {} of {total}", idx + 1),
            (_, _, total) if total > 0 => format!("{total} tracks"),
            _ => "Nothing queued".to_owned(),
        };
        self.queue_drawer_subtitle.set_visible(!items.is_empty());
        self.queue_drawer_subtitle.set_text(&subtitle);

        let mut last_section: Option<&'static str> = None;
        for (index, item) in items.iter().enumerate() {
            let section = match current {
                Some(cur) if index < cur => Some("Played"),
                Some(cur) if index == cur => Some("Now playing"),
                Some(_) => Some("Up next"),
                None => None,
            };
            if section != last_section {
                last_section = section;
                if let Some(section_name) = section {
                    self.queue_list
                        .append(&label(section_name, "okp-music-queue-section"));
                }
            }
            let title = self.queue_item_title(&albums, item);
            let row = gtk::Button::new();
            row.set_has_frame(false);
            row.add_css_class("okp-music-queue-row");
            let is_current = Some(index) == current;
            if is_current {
                row.add_css_class("is-current");
            } else if current.is_some_and(|cur| index < cur) {
                row.add_css_class("is-played");
            }
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            if is_current {
                let wave = gtk::Image::from_icon_name("okp-media-playback-start-symbolic");
                wave.set_pixel_size(12);
                wave.add_css_class("okp-music-track-wave");
                content.append(&wave);
            } else {
                let number = gtk::Label::new(Some(&(index + 1).to_string()));
                number.set_width_chars(2);
                number.add_css_class("okp-music-track-number");
                content.append(&number);
            }
            let row_title = label(&title, "okp-music-track-title");
            row.set_tooltip_text(Some(&title));
            row_title.set_hexpand(true);
            // Two lines before the ellipsis: long classical and prog titles stay readable.
            row_title.set_wrap(true);
            row_title.set_wrap_mode(pango::WrapMode::WordChar);
            row_title.set_lines(2);
            row_title.set_ellipsize(pango::EllipsizeMode::End);
            content.append(&row_title);
            row.set_child(Some(&content));
            let state = Rc::clone(&self.state);
            row.connect_clicked(move |_| crate::music_lane::jump_music(&state, index));
            self.queue_list.append(&row);
        }
        if items.is_empty() {
            let empty = label("Nothing queued", "okp-music-empty-text");
            empty.set_margin_top(24);
            empty.set_margin_start(8);
            self.queue_list.append(&empty);
        }
    }

    fn queue_item_title(&self, albums: &[MusicAlbum], item: &PlaylistItem) -> String {
        match item {
            PlaylistItem::Local(path) => music_library::locate_track(albums, path)
                .map(|(album, i)| album.tracks[i].title.clone())
                .unwrap_or_else(|| item.display_name()),
            PlaylistItem::Url(url) => okp_core::jellyfin::direct_play_title(url)
                .or_else(|| self.state.borrow().playlist.entry_title(item))
                .unwrap_or_else(|| item.display_name()),
        }
    }

    fn selected_album(&self, current: Option<&Path>) -> Option<SelectedAlbum> {
        let selected = self.selected.borrow().clone();
        match self.source.get() {
            MusicSource::Jellyfin => {
                let albums = self.remote_albums.borrow();
                if let Some(id) = selected
                    && let Some(album) = albums.iter().find(|a| a.id == id)
                {
                    return Some(SelectedAlbum::Remote(album.clone()));
                }
                albums.first().cloned().map(SelectedAlbum::Remote)
            }
            MusicSource::Local => {
                let albums = self.albums.borrow();
                if let Some(id) = selected
                    && let Some(album) = albums.iter().find(|a| a.id == id)
                {
                    return Some(SelectedAlbum::Local(album.clone()));
                }
                if let Some(path) = current
                    && let Some((album, _)) = music_library::locate_track(&albums, path)
                {
                    return Some(SelectedAlbum::Local(album.clone()));
                }
                albums.first().cloned().map(SelectedAlbum::Local)
            }
        }
    }

    /// What the page says of an album whose songs it does not ask for by itself.
    fn why_no_tracks(&self, album: &str) -> Option<&'static str> {
        let failed = self.remote_tracks_failed.borrow();
        failed
            .as_ref()
            .filter(|(id, _)| id == album)
            .map(|(_, why)| *why)
    }

    fn ensure_remote_tracks(&self, album: &RemoteMusicAlbum) {
        if self.why_no_tracks(&album.id).is_some() {
            return; // it is on screen with that, and every page drawn would ask again
        }
        self.remote_tracks_failed.take();
        if self.remote_tracks.borrow().contains_key(&album.id)
            || !self
                .remote_tracks_loading
                .borrow_mut()
                .insert(album.id.clone())
        {
            return;
        }
        let Some(lib) = self.library.borrow().as_ref().and_then(|w| w.upgrade()) else {
            self.remote_tracks_loading.borrow_mut().remove(&album.id);
            return;
        };
        let Some(me) = self.me() else { return };
        let album_id = album.id.clone();
        let root_id = album.root_id.clone();
        lib.load_music_album_tracks(root_id, album_id.clone(), move |tracks| {
            me.remote_tracks_loading.borrow_mut().remove(&album_id);
            me.take_remote_tracks(album_id, tracks);
        });
    }

    fn render(&self) {
        let (width, height) = self.window_size();
        let narrow = width < MUSIC_NARROW_WIDTH;
        let now = self.now_playing.borrow().clone();
        let current = now.as_ref().map(|now| now.path.clone());
        let playing = now.as_ref().is_some_and(|now| now.live && !now.paused);
        let selected = self.selected_album(current.as_deref());
        let selected_id = selected.as_ref().map(|a| a.id().to_owned());

        let queue_open = self.queue_drawer_revealer.reveals_child();
        let hide_grid_for_queue = !narrow && queue_open && width < 1160;
        let has_remote = !self.remote_albums.borrow().is_empty();
        // One album and no other source: the page is that album. A grid of one would show
        // the same cover and title twice and a search field over a list of one.
        let lone = lone_album(
            self.albums.borrow().len(),
            has_remote,
            self.search.text().as_str(),
        ) && selected.is_some();
        self.lone_album.set(lone);
        // Nothing to list at all: one message for the page, not one per pane.
        let empty_library =
            self.albums.borrow().is_empty() && !has_remote && self.search.text().is_empty();
        let show_grid = !lone
            && !empty_library
            && !hide_grid_for_queue
            && (!narrow || self.narrow_shows_grid.get() || selected.is_none());
        let show_detail = !narrow || !show_grid;
        let grid_w = music_grid_pane_width(width, if queue_open { QUEUE_WIDTH } else { 0 });
        let beside = show_grid && !narrow;
        self.grid_pane.set_visible(show_grid);
        self.detail_pane.set_visible(show_detail);
        // Alone, the album keeps a readable measure in the middle of a wide window; its
        // backdrop still runs the full width.
        let side = if lone {
            ((width - LONE_ALBUM_MEASURE) / 2).max(0)
        } else {
            0
        };
        self.lone_side.set(side);
        // No grid beside it: no divider on its left edge.
        if show_grid {
            self.detail_pane.remove_css_class("is-alone");
        } else {
            self.detail_pane.add_css_class("is-alone");
        }
        let pane_width = if narrow { width } else { grid_w };
        self.grid_pane
            .set_size_request(if narrow { -1 } else { grid_w }, -1);
        self.grid_pane.set_hexpand(narrow);
        let pad = if narrow { 20 } else { GRID_PAD };
        let columns = if narrow {
            (pane_width / 198).max(1)
        } else {
            music_grid_columns(pane_width, pad, GRID_GAP)
        };
        let card = ((pane_width - 2 * pad - GRID_GAP * (columns - 1) - 16) / columns).max(116);

        let grid_key = GridKey {
            source: self.source.get(),
            revision: self.revision.get(),
            query: self.search.text().to_string(),
            selected: selected_id.clone(),
            current: current.clone(),
            playing,
            columns,
            card,
            has_remote,
        };
        if show_grid && self.grid_key.borrow().as_ref() != Some(&grid_key) {
            *self.grid_key.borrow_mut() = Some(grid_key.clone());
            self.build_grid(&grid_key, current.as_deref());
        }

        let detail_key = DetailKey {
            source: self.source.get(),
            revision: self.revision.get(),
            selected: selected_id,
            current: current.clone(),
            narrow,
            beside,
            lone,
            side,
            playing,
            tracks_rev: self.tracks_rev.get(),
        };
        if show_detail && self.detail_key.borrow().as_ref() != Some(&detail_key) {
            *self.detail_key.borrow_mut() = Some(detail_key);
            self.build_detail(
                selected.as_ref(),
                current.as_deref(),
                (narrow, beside),
                playing,
            );
        }

        let now_key = NowKey {
            current,
            revision: self.revision.get(),
            width: self.now_page.width().max(0),
            height,
            queue: crate::music_lane::music_queue(&self.state.borrow()),
        };
        if self.showing_now.get() && self.now_key.borrow().as_ref() != Some(&now_key) {
            *self.now_key.borrow_mut() = Some(now_key);
            self.build_now(width, height);
        }
    }

    fn build_grid(&self, key: &GridKey, current: Option<&Path>) {
        self.remote_covers.borrow_mut().clear();
        clear_box(&self.grid_host);
        let query = key.query.trim().to_lowercase();
        let grid = gtk::Grid::new();
        grid.add_css_class("okp-music-grid");
        grid.set_column_spacing(GRID_GAP as u32);
        grid.set_row_spacing(18);
        let mut count = 0i32;

        match key.source {
            MusicSource::Jellyfin => {
                let albums = self.remote_albums.borrow();
                let textures = self.remote_textures.borrow();
                for album in albums.iter().filter(|a| {
                    query.is_empty()
                        || a.title.to_lowercase().contains(&query)
                        || a.artist
                            .as_deref()
                            .is_some_and(|art| art.to_lowercase().contains(&query))
                }) {
                    let byline = match (&album.artist, album.year) {
                        (Some(a), Some(y)) => format!("{a} · {y}"),
                        (Some(a), None) => a.clone(),
                        (None, Some(y)) => y.to_string(),
                        (None, None) => String::new(),
                    };
                    let card = self.build_album_card_widget(
                        &album.id,
                        &album.title,
                        album.artist.as_deref(),
                        &byline,
                        textures.get(&album.id),
                        key.card,
                        current
                            .and_then(|p| {
                                okp_core::jellyfin::queued_music_album(&p.to_string_lossy())
                            })
                            .as_deref()
                            == Some(album.id.as_str()),
                        key.playing,
                        key.selected.as_deref(),
                        Some(SelectedAlbum::Remote(album.clone())),
                    );
                    grid.attach(&card, count % key.columns, count / key.columns, 1, 1);
                    count += 1;
                }
            }
            MusicSource::Local => {
                let albums = self.albums.borrow();
                let textures = self.local_textures.borrow();
                for album in albums.iter().filter(|a| a.matches(&key.query)) {
                    let holds_current =
                        current.is_some_and(|path| album.track_index(path).is_some());
                    let card = self.build_album_card_widget(
                        &album.id,
                        &album.title,
                        album.artist.as_deref(),
                        &album.byline(),
                        textures.get(&album.id),
                        key.card,
                        holds_current,
                        key.playing,
                        key.selected.as_deref(),
                        Some(SelectedAlbum::Local(album.clone())),
                    );
                    grid.attach(&card, count % key.columns, count / key.columns, 1, 1);
                    count += 1;
                }
            }
        }

        if count == 0 {
            let empty = gtk::Box::new(gtk::Orientation::Vertical, 8);
            empty.add_css_class("okp-music-empty");
            empty.set_halign(gtk::Align::Center);
            empty.set_valign(gtk::Align::Center);
            empty.set_vexpand(true);
            let icon = gtk::Image::from_icon_name("okp-audio-x-generic-symbolic");
            icon.set_pixel_size(32);
            icon.add_css_class("okp-music-empty-text");
            icon.set_halign(gtk::Align::Center);
            empty.append(&icon);
            let (title, body) = if !query.is_empty() {
                (
                    "No matching albums",
                    "Try another album or artist".to_owned(),
                )
            } else if key.source == MusicSource::Jellyfin {
                (
                    "No Jellyfin albums",
                    "Connect a Music library in Jellyfin".to_owned(),
                )
            } else {
                (
                    "No local albums yet",
                    music_library_root()
                        .map(|root| format!("Add album folders to {}", root.display()))
                        .unwrap_or_else(|| "Add album folders to your Music folder".to_owned()),
                )
            };
            let title_lbl = label(title, "okp-music-empty-title");
            title_lbl.set_halign(gtk::Align::Center);
            empty.append(&title_lbl);
            let body = label(&body, "okp-music-empty-text");
            body.set_wrap(true);
            body.set_justify(gtk::Justification::Center);
            body.set_halign(gtk::Align::Center);
            empty.append(&body);
            self.grid_host.append(&empty);
            return;
        }
        self.grid_host.append(&grid);
    }

    #[allow(clippy::too_many_arguments)]
    fn build_album_card_widget(
        &self,
        id: &str,
        title_text: &str,
        artist_opt: Option<&str>,
        byline_text: &str,
        texture: Option<&gdk::Texture>,
        size: i32,
        holds_current: bool,
        playing: bool,
        selected: Option<&str>,
        payload: Option<SelectedAlbum>,
    ) -> gtk::Widget {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        card.add_css_class("okp-music-card");
        if Some(id) == selected {
            card.add_css_class("is-selected");
        }
        if holds_current {
            card.add_css_class("is-current");
        }
        let overlay = gtk::Overlay::new();
        let cover = rounded_artwork(
            texture,
            title_text,
            artist_opt,
            size,
            "okp-music-card-cover",
        );
        let select = gtk::Button::new();
        if matches!(payload, Some(SelectedAlbum::Remote(_))) {
            self.remote_covers
                .borrow_mut()
                .insert(id.to_owned(), cover.clone());
        }
        select.set_has_frame(false);
        select.add_css_class("okp-music-card-button");
        select.set_child(Some(&cover));
        overlay.set_child(Some(&select));

        let badge_icon = if holds_current && playing {
            "okp-media-playback-pause-symbolic"
        } else {
            "okp-media-playback-start-symbolic"
        };
        let badge = icon_button(
            badge_icon,
            if holds_current && playing {
                "Pause"
            } else {
                "Play album"
            },
            "okp-music-card-badge",
        );
        badge.set_halign(gtk::Align::End);
        badge.set_valign(gtk::Align::End);
        badge.set_margin_end(10);
        badge.set_margin_bottom(10);
        if holds_current && playing {
            badge.add_css_class("is-playing");
        }
        overlay.add_overlay(&badge);
        card.append(&overlay);

        let title = label(title_text, "okp-music-card-title");
        title.set_margin_start(4);
        title.set_max_width_chars(1);
        title.set_size_request(size, -1);
        card.append(&title);
        if !byline_text.is_empty() {
            let byline = label(byline_text, "okp-music-card-byline");
            byline.set_margin_start(4);
            byline.set_max_width_chars(1);
            byline.set_size_request(size, -1);
            card.append(&byline);
        }

        if let Some(me) = self.me()
            && let Some(payload) = payload
        {
            let select_id = id.to_owned();
            let select_me = Rc::clone(&me);
            select.connect_clicked(move |_| {
                *select_me.selected.borrow_mut() = Some(select_id.clone());
                if select_me.remote_tracks_failed.take().is_some() {
                    select_me.tracks_rev.set(select_me.tracks_rev.get() + 1); // asks again
                }
                select_me.narrow_shows_grid.set(false);
                select_me.render();
            });
            let badge_me = Rc::clone(&me);
            badge.connect_clicked(move |_| {
                if holds_current {
                    crate::music_lane::toggle_music(&badge_me.state);
                } else {
                    *badge_me.selected.borrow_mut() = Some(payload.id().to_owned());
                    match &payload {
                        SelectedAlbum::Local(album) => {
                            crate::music_lane::play_album_track(&badge_me.state, album, 0, 0.0);
                        }
                        SelectedAlbum::Remote(album) => {
                            badge_me.play_remote_album(album, 0, false, false);
                        }
                    }
                }
                badge_me.update();
            });
        }
        card.upcast()
    }

    pub(crate) fn play_remote_album(
        &self,
        album: &RemoteMusicAlbum,
        start_index: usize,
        shuffle: bool,
        enqueue_only: bool,
    ) {
        let Some(lib) = self.library.borrow().as_ref().and_then(|w| w.upgrade()) else {
            return;
        };
        let known = self.remote_tracks.borrow().get(&album.id).cloned();
        let (root_id, album_id) = (album.root_id.clone(), album.id.clone());
        if let Some(tracks) = known {
            lib.play_remote_music_album(
                root_id,
                album_id,
                tracks,
                start_index,
                shuffle,
                enqueue_only,
            );
            return;
        }
        let (me, id) = (self.me(), album.id.clone());
        lib.read_and_play_album(
            root_id,
            album_id,
            start_index,
            shuffle,
            enqueue_only,
            move |tracks| {
                if let Some(me) = me {
                    me.take_remote_tracks(id, tracks.cloned());
                }
            },
        );
    }

    /// The songs of `album`, or none when the server did not tell them: that is not an album
    /// without songs, and it is asked for again when the viewer looks at it anew.
    fn take_remote_tracks(&self, album: String, tracks: Option<Vec<RemoteMusicTrack>>) {
        match tracks {
            Some(tracks) => {
                if self.why_no_tracks(&album).is_some() {
                    self.remote_tracks_failed.take();
                }
                self.remote_tracks.borrow_mut().insert(album, tracks);
            }
            None => {
                // That of the open album stays: without it the page would ask by itself again.
                let mut failed = self.remote_tracks_failed.borrow_mut();
                if failed.as_ref().is_none_or(|(id, _)| *id == album) {
                    *failed = Some((album, TRACKS_FAILED));
                }
            }
        }
        self.tracks_rev.set(self.tracks_rev.get() + 1);
        self.render();
    }

    fn build_detail(
        &self,
        album: Option<&SelectedAlbum>,
        current: Option<&Path>,
        (narrow, beside): (bool, bool),
        playing: bool,
    ) {
        clear_box(&self.detail_host);
        let Some(album) = album else {
            let empty = gtk::Box::new(gtk::Orientation::Vertical, 10);
            empty.add_css_class("okp-music-empty");
            empty.set_halign(gtk::Align::Center);
            empty.set_valign(gtk::Align::Center);
            empty.set_vexpand(true);
            let badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            badge.add_css_class("okp-music-empty-badge");
            badge.set_size_request(72, 72);
            badge.set_halign(gtk::Align::Center);
            let icon = gtk::Image::from_icon_name("okp-audio-x-generic-symbolic");
            icon.set_pixel_size(34);
            icon.add_css_class("okp-music-empty-text");
            icon.set_hexpand(true);
            icon.set_halign(gtk::Align::Center);
            icon.set_valign(gtk::Align::Center);
            badge.append(&icon);
            empty.append(&badge);
            let title = label("No albums yet", "okp-music-empty-title");
            title.set_halign(gtk::Align::Center);
            empty.append(&title);
            // Wrapped, never cut: the folder is the one thing the reader needs from it.
            let body = gtk::Label::new(Some(&format!(
                "Add album folders to {}, or connect Jellyfin in Library.",
                crate::jellyfin_view::local_music_folder_label()
            )));
            body.add_css_class("okp-music-empty-text");
            body.set_wrap(true);
            body.set_wrap_mode(pango::WrapMode::WordChar);
            body.set_justify(gtk::Justification::Center);
            body.set_max_width_chars(44);
            body.set_halign(gtk::Align::Center);
            empty.append(&body);
            self.detail_host.set_vexpand(true);
            self.detail_host.append(&empty);
            return;
        };

        let (texture, year, genres, overview, source_tag, track_count, total_dur) = match album {
            SelectedAlbum::Local(a) => (
                self.local_textures.borrow().get(&a.id).cloned(),
                a.year,
                a.genres.clone(),
                a.overview.clone(),
                "On this computer",
                a.tracks.len(),
                a.total_duration(),
            ),
            SelectedAlbum::Remote(a) => {
                self.ensure_remote_tracks(a);
                let tracks = self.remote_tracks.borrow().get(&a.id).cloned();
                let count = tracks.as_ref().map_or(0, Vec::len);
                let dur = tracks.as_ref().and_then(|ts| {
                    let sum: f64 = ts.iter().filter_map(|t| t.duration).sum();
                    (sum > 0.0).then_some(sum)
                });
                (
                    self.remote_textures.borrow().get(&a.id).cloned(),
                    a.year,
                    a.genres.clone(),
                    a.overview.clone(),
                    "Jellyfin",
                    count,
                    dur,
                )
            }
        };

        let compact = narrow || beside || self.window_size().0 < 1120;
        let hero_height = if compact { 182 } else { 244 };
        let hero = gtk::Overlay::new();
        hero.add_css_class("okp-music-hero");
        hero.set_overflow(gtk::Overflow::Hidden);
        hero.set_size_request(-1, hero_height);
        hero.set_vexpand(false);
        let backdrop = ambient_backdrop_draw(
            texture.as_ref(),
            album.title(),
            album.artist(),
            self.is_dark(),
        );
        hero.set_child(Some(&backdrop));

        let side = self.lone_side.get();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.set_valign(gtk::Align::Center);
        content.set_margin_start(side);
        content.set_margin_end(side);
        // "Albums" leads back to the grid; a library of one album has no grid to go back to.
        if narrow && !self.lone_album.get() {
            let back = gtk::Button::new();
            back.set_has_frame(false);
            back.add_css_class("okp-music-back");
            back.set_halign(gtk::Align::Start);
            let back_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let back_icon = gtk::Image::from_icon_name("okp-go-previous-symbolic");
            back_icon.set_pixel_size(14);
            back_box.append(&back_icon);
            back_box.append(&gtk::Label::new(Some("Albums")));
            back.set_child(Some(&back_box));
            if let Some(me) = self.me() {
                back.connect_clicked(move |_| {
                    me.narrow_shows_grid.set(true);
                    me.render();
                });
            }
            content.append(&back);
        }

        let row = gtk::Box::new(gtk::Orientation::Horizontal, if compact { 18 } else { 24 });
        row.add_css_class("okp-music-hero-row");
        let cover_size = if compact {
            NARROW_HERO_COVER
        } else {
            HERO_COVER
        };
        row.append(&rounded_artwork(
            texture.as_ref(),
            album.title(),
            album.artist(),
            cover_size,
            "okp-music-hero-cover",
        ));

        let info = gtk::Box::new(gtk::Orientation::Vertical, 4);
        info.set_valign(gtk::Align::Center);
        info.set_hexpand(true);
        let title = label(album.title(), "okp-music-album-title");
        title.set_wrap(true);
        title.set_wrap_mode(pango::WrapMode::WordChar);
        title.set_lines(2);
        title.set_tooltip_text(Some(album.title()));
        if compact {
            title.add_css_class("is-narrow");
        }
        info.append(&title);
        if let Some(artist) = album.artist() {
            info.append(&label(artist, "okp-music-album-artist"));
        }

        let mut summary_parts = Vec::new();
        if let Some(y) = year {
            summary_parts.push(y.to_string());
        }
        if track_count > 0 {
            summary_parts.push(format!(
                "{track_count} song{}",
                if track_count == 1 { "" } else { "s" }
            ));
        }
        if let Some(dur) = total_dur
            && dur > 0.0
        {
            summary_parts.push(format_total_minutes(dur));
        }
        summary_parts.push(source_tag.to_owned());
        let summary = label(&summary_parts.join("  ·  "), "okp-music-album-summary");
        // Beside a cover in a narrow window the line wraps instead of widening the page.
        summary.set_wrap(true);
        summary.set_wrap_mode(pango::WrapMode::WordChar);
        summary.set_lines(2);
        info.append(&summary);

        if !genres.is_empty() {
            let chip_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            chip_row.add_css_class("okp-music-genre-row");
            for g in genres.iter().take(if compact { 2 } else { 4 }) {
                let chip = gtk::Label::new(Some(g));
                chip.add_css_class("okp-music-genre-chip");
                chip.set_ellipsize(pango::EllipsizeMode::End);
                chip.set_max_width_chars(16);
                chip_row.append(&chip);
            }
            info.append(&chip_row);
        }

        if let Some(desc) = overview {
            let summary = desc.split_whitespace().collect::<Vec<_>>().join(" ");
            let desc_lbl = gtk::Label::new(Some(&summary));
            desc_lbl.add_css_class("okp-music-album-overview");
            desc_lbl.set_xalign(0.0);
            desc_lbl.set_wrap(true);
            desc_lbl.set_wrap_mode(pango::WrapMode::WordChar);
            desc_lbl.set_tooltip_text(Some(&desc));
            desc_lbl.set_lines(if compact { 2 } else { 3 });
            desc_lbl.set_ellipsize(pango::EllipsizeMode::End);
            desc_lbl.set_max_width_chars(62);
            info.append(&desc_lbl);
        }

        let cta_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        cta_row.add_css_class("okp-music-cta-row");

        let album_is_current = match album {
            SelectedAlbum::Local(a) => current.is_some_and(|p| a.track_index(p).is_some()),
            SelectedAlbum::Remote(a) => current.is_some_and(|p| {
                let raw = p.to_string_lossy();
                self.remote_tracks
                    .borrow()
                    .get(&a.id)
                    .is_some_and(|ts| ts.iter().any(|t| raw.contains(&t.id)))
            }),
        };
        let (play_icon_name, play_label_text) = album_detail_cta(album_is_current, playing);
        let play = gtk::Button::new();
        play.add_css_class("okp-music-play-album");
        let play_box = gtk::Box::new(gtk::Orientation::Horizontal, 7);
        let play_icon = gtk::Image::from_icon_name(play_icon_name);
        play_icon.set_pixel_size(13);
        play_box.append(&play_icon);
        play_box.append(&gtk::Label::new(Some(play_label_text)));
        play.set_child(Some(&play_box));

        let shuffle = gtk::Button::new();
        shuffle.add_css_class("okp-music-secondary-pill");
        shuffle.set_has_frame(false);
        let shuf_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        shuf_box.append(&shuffle_glyph(14));
        shuf_box.append(&gtk::Label::new(Some("Shuffle")));
        shuffle.set_child(Some(&shuf_box));

        let up_next = gtk::Button::new();
        up_next.add_css_class("okp-music-secondary-pill");
        up_next.set_has_frame(false);
        let add_box = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        let add_icon = gtk::Image::from_icon_name("okp-list-add-symbolic");
        add_icon.set_pixel_size(13);
        add_box.append(&add_icon);
        add_box.append(&gtk::Label::new(Some("Up Next")));
        up_next.set_child(Some(&add_box));

        if let Some(me) = self.me() {
            let a1 = album.clone();
            let me1 = Rc::clone(&me);
            play.connect_clicked(move |_| {
                if album_is_current {
                    crate::music_lane::toggle_music(&me1.state);
                } else {
                    match &a1 {
                        SelectedAlbum::Local(local) => {
                            crate::music_lane::play_album_track(&me1.state, local, 0, 0.0);
                        }
                        SelectedAlbum::Remote(remote) => {
                            me1.play_remote_album(remote, 0, false, false);
                        }
                    }
                }
                me1.update();
            });
            let a2 = album.clone();
            let me2 = Rc::clone(&me);
            shuffle.connect_clicked(move |_| {
                match &a2 {
                    SelectedAlbum::Local(local) => {
                        let mut items: Vec<_> = local
                            .tracks
                            .iter()
                            .map(|t| PlaylistItem::Local(t.path.clone()))
                            .collect();
                        crate::music_lane::shuffle_album(&mut items);
                        crate::music_lane::start_lane(&me2.state, MediaLane::Music, items, 0, 0.0);
                    }
                    SelectedAlbum::Remote(remote) => {
                        me2.play_remote_album(remote, 0, true, false);
                    }
                }
                me2.update();
            });
            let a3 = album.clone();
            let me3 = Rc::clone(&me);
            up_next.connect_clicked(move |_| {
                match &a3 {
                    SelectedAlbum::Local(local) => {
                        let items: Vec<PlaylistItem> = local
                            .tracks
                            .iter()
                            .map(|t| PlaylistItem::Local(t.path.clone()))
                            .collect();
                        if let Some(lib) = me3.library.borrow().as_ref().and_then(|w| w.upgrade()) {
                            lib.append_album(items, &local.title);
                        }
                    }
                    SelectedAlbum::Remote(remote) => {
                        me3.play_remote_album(remote, 0, false, true);
                    }
                }
                me3.update();
            });
        }
        cta_row.append(&play);
        cta_row.append(&shuffle);
        cta_row.append(&up_next);
        // Beside the cover while there is room; under it in a narrow window or pane, where three
        // buttons next to a cover would push the page wider than that.
        if narrow || beside {
            row.append(&info);
            content.append(&row);
            cta_row.add_css_class("is-below");
            content.append(&cta_row);
        } else {
            info.append(&cta_row);
            row.append(&info);
            content.append(&row);
        }
        hero.add_overlay(&content);
        hero.set_measure_overlay(&content, true);
        self.detail_host.append(&hero);

        let list_wrap = gtk::Box::new(gtk::Orientation::Vertical, 0);
        list_wrap.add_css_class("okp-music-tracks");
        if narrow {
            list_wrap.add_css_class("is-narrow");
        }
        list_wrap.set_halign(gtk::Align::Fill);
        list_wrap.set_size_request(-1, -1);
        list_wrap.set_margin_start(side);
        list_wrap.set_margin_end(side);

        match album {
            SelectedAlbum::Local(local) => {
                let current_index = current.and_then(|path| local.track_index(path));
                for (index, track) in local.tracks.iter().enumerate() {
                    let is_current = current_index == Some(index);
                    let row = self.build_track_row(
                        index,
                        track.number,
                        &track.title,
                        track.duration,
                        is_current,
                        playing,
                    );
                    if let Some(me) = self.me() {
                        let a = local.clone();
                        row.connect_clicked(move |_| {
                            if is_current {
                                crate::music_lane::toggle_music(&me.state);
                            } else {
                                crate::music_lane::play_album_track(&me.state, &a, index, 0.0);
                            }
                            me.update();
                        });
                    }
                    list_wrap.append(&row);
                }
            }
            SelectedAlbum::Remote(remote) => {
                let tracks_opt = self.remote_tracks.borrow().get(&remote.id).cloned();
                let failed = self.why_no_tracks(&remote.id);
                match tracks_opt {
                    None => {
                        let text = failed.unwrap_or("Loading tracks…");
                        let loading = label(text, "okp-music-empty-text");
                        loading.set_margin_top(16);
                        loading.set_margin_start(12);
                        list_wrap.append(&loading);
                    }
                    Some(tracks) if tracks.is_empty() => {
                        let empty = label(
                            "No playable tracks found in this album.",
                            "okp-music-empty-text",
                        );
                        empty.set_margin_top(16);
                        empty.set_margin_start(12);
                        list_wrap.append(&empty);
                    }
                    Some(tracks) => {
                        let current_id = current.and_then(|p| {
                            okp_core::jellyfin::queued_music_track(&p.to_string_lossy())
                        });
                        let multi_disc = tracks.iter().any(|t| t.disc != tracks[0].disc);
                        for (index, track) in tracks.iter().enumerate() {
                            if multi_disc && (index == 0 || tracks[index - 1].disc != track.disc) {
                                let heading = label(
                                    &format!("Disc {}", track.disc),
                                    "okp-music-album-summary",
                                );
                                heading.set_margin_start(12);
                                heading.set_margin_top(8);
                                list_wrap.append(&heading);
                            }
                            let is_current = current_id.as_deref() == Some(track.id.as_str());
                            let row = self.build_track_row(
                                index,
                                track.number,
                                &track.title,
                                track.duration,
                                is_current,
                                playing,
                            );
                            if let Some(me) = self.me() {
                                let r = remote.clone();
                                row.connect_clicked(move |_| {
                                    if is_current {
                                        crate::music_lane::toggle_music(&me.state);
                                    } else {
                                        me.play_remote_album(&r, index, false, false);
                                    }
                                    me.update();
                                });
                            }
                            list_wrap.append(&row);
                        }
                    }
                }
            }
        }
        self.detail_host.append(&list_wrap);
    }

    fn build_track_row(
        &self,
        index: usize,
        number: Option<u32>,
        title_text: &str,
        duration_opt: Option<f64>,
        is_current: bool,
        playing: bool,
    ) -> gtk::Button {
        let row = gtk::Button::new();
        row.set_has_frame(false);
        row.add_css_class("okp-music-track");
        if is_current {
            row.add_css_class("is-current");
        }
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        if is_current {
            let wave = gtk::DrawingArea::new();
            wave.set_content_width(22);
            wave.set_content_height(16);
            wave.add_css_class("okp-music-track-wave");
            wave.set_valign(gtk::Align::Center);
            wave.set_draw_func(move |area, cr, width, height| {
                let color = area.color();
                cr.set_source_rgba(
                    f64::from(color.red()),
                    f64::from(color.green()),
                    f64::from(color.blue()),
                    f64::from(color.alpha()),
                );
                let bars = if playing {
                    [0.35, 0.72, 1.0, 0.54, 0.86, 0.42]
                } else {
                    [0.24, 0.24, 0.24, 0.24, 0.24, 0.24]
                };
                let step = f64::from(width) / bars.len() as f64;
                for (i, level) in bars.iter().enumerate() {
                    let h = f64::from(height) * level;
                    cr.rectangle(
                        i as f64 * step + step * 0.3,
                        (f64::from(height) - h) / 2.0,
                        step * 0.4,
                        h,
                    );
                }
                let _ = cr.fill();
            });
            content.append(&wave);
        } else {
            let lead_stack = gtk::Stack::new();
            lead_stack.set_size_request(24, 18);
            lead_stack.set_hhomogeneous(true);
            lead_stack.set_valign(gtk::Align::Center);
            let num_lbl = gtk::Label::new(Some(
                &number
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| (index + 1).to_string()),
            ));
            num_lbl.set_xalign(0.5);
            num_lbl.add_css_class("okp-music-track-number");
            let hover_play = gtk::Image::from_icon_name("okp-media-playback-start-symbolic");
            hover_play.set_pixel_size(12);
            hover_play.add_css_class("okp-music-track-hover-play");
            lead_stack.add_named(&num_lbl, Some("num"));
            lead_stack.add_named(&hover_play, Some("play"));
            lead_stack.set_visible_child_name("num");

            let motion = gtk::EventControllerMotion::new();
            let s_enter = lead_stack.clone();
            motion.connect_enter(move |_, _, _| s_enter.set_visible_child_name("play"));
            let s_leave = lead_stack.clone();
            motion.connect_leave(move |_| s_leave.set_visible_child_name("num"));
            row.add_controller(motion);
            content.append(&lead_stack);
        }
        let title = label(title_text, "okp-music-track-title");
        row.set_tooltip_text(Some(title_text));
        title.set_hexpand(true);
        content.append(&title);
        let duration = gtk::Label::new(Some(
            &duration_opt
                .map(music_library::format_clock)
                .unwrap_or_default(),
        ));
        duration.add_css_class("okp-music-track-duration");
        content.append(&duration);
        row.set_child(Some(&content));
        row
    }

    fn build_now(&self, width: i32, height: i32) {
        clear_box(&self.now_host);
        let now = self.now_playing.borrow().clone();
        let albums = self.albums.borrow();
        let located = now
            .as_ref()
            .and_then(|now| music_library::locate_track(&albums, &now.path));
        let content_height = height - NAV_HEIGHT - BAR_HEIGHT;
        let queue_w = if self.queue_drawer_revealer.reveals_child() {
            316
        } else {
            0
        };
        let page_w = if self.now_page.width() > 0 {
            self.now_page.width()
        } else {
            width
        };
        let layout = okp_core::shell_layout::now_playing_layout(page_w - queue_w, content_height);
        let art = layout.art;
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.add_css_class("okp-now-column");
        column.set_halign(gtk::Align::Center);
        column.set_valign(gtk::Align::Center);
        column.set_vexpand(true);
        column.set_margin_top(NAV_HEIGHT);
        let Some(now) = now else {
            let badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            badge.add_css_class("okp-music-empty-badge");
            badge.set_size_request(88, 88);
            badge.set_halign(gtk::Align::Center);
            badge.set_margin_bottom(14);
            let icon = gtk::Image::from_icon_name("okp-audio-x-generic-symbolic");
            icon.set_pixel_size(38);
            icon.add_css_class("okp-music-empty-text");
            icon.set_hexpand(true);
            icon.set_halign(gtk::Align::Center);
            icon.set_valign(gtk::Align::Center);
            badge.append(&icon);
            column.append(&badge);
            let empty_title = label("Nothing playing", "okp-now-title");
            empty_title.set_halign(gtk::Align::Center);
            column.append(&empty_title);
            let hint = label(
                "Choose an album in Music to start listening",
                "okp-now-artist",
            );
            hint.set_halign(gtk::Align::Center);
            column.append(&hint);
            self.now_host.append(&column);
            return;
        };
        let (title, artist, texture, album_title) = match located {
            Some((album, index)) => (
                album.tracks[index].title.clone(),
                album.artist.clone().unwrap_or_default(),
                self.local_textures.borrow().get(&album.id).cloned(),
                Some(album.title.clone()),
            ),
            None => {
                let raw = now.path.to_string_lossy().into_owned();
                if let Some((album_title, artist, tex)) = self.remote_meta(&raw)
                    && raw.starts_with("okpjellyfin://")
                {
                    let dp_title = okp_core::jellyfin::direct_play_title(&raw)
                        .unwrap_or_else(|| album_title.clone());
                    (dp_title, artist, tex, Some(album_title))
                } else {
                    (
                        crate::music_lane::display_title(
                            &now.path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                        ),
                        String::new(),
                        None,
                        None,
                    )
                }
            }
        };

        // The stage: a soft wash of the artwork's own colours behind everything, then the
        // artwork and its text. The wash is a tiny copy of the cover stretched over the page,
        // so it costs one small texture and carries no detail that competes with the text.
        let stage = gtk::Overlay::new();
        stage.add_css_class("okp-now-stage");
        stage.set_hexpand(true);
        stage.set_vexpand(true);
        stage.set_overflow(gtk::Overflow::Hidden);
        stage.set_child(Some(&gtk::Box::new(gtk::Orientation::Vertical, 0)));
        if let Some(wash) = texture.as_ref().and_then(wash_texture) {
            let backdrop = gtk::Picture::for_paintable(&wash);
            backdrop.add_css_class("okp-now-backdrop");
            backdrop.set_content_fit(gtk::ContentFit::Cover);
            backdrop.set_can_shrink(true);
            backdrop.set_can_target(false);
            stage.add_overlay(&backdrop);
        }
        let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
        scrim.add_css_class("okp-now-scrim");
        scrim.set_can_target(false);
        stage.add_overlay(&scrim);

        let art_frame = rounded_artwork(
            texture.as_ref(),
            &title,
            (!artist.is_empty()).then_some(artist.as_str()),
            art,
            "okp-now-art",
        );
        let title_label = gtk::Label::new(Some(&title));
        title_label.add_css_class("okp-now-title");
        title_label.set_tooltip_text(Some(&title));
        let artist_label = (!artist.is_empty()).then(|| {
            let artist_label = gtk::Label::new(Some(&artist));
            artist_label.add_css_class("okp-now-artist");
            artist_label.set_ellipsize(pango::EllipsizeMode::End);
            artist_label
        });
        let album_link = album_title.map(|album_title| {
            let link = gtk::Button::new();
            link.set_has_frame(false);
            link.add_css_class("okp-now-album-link");
            let link_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let album_label = gtk::Label::new(Some(&album_title));
            album_label.set_max_width_chars(42);
            album_label.set_ellipsize(pango::EllipsizeMode::End);
            link.set_tooltip_text(Some(&album_title));
            link_box.append(&album_label);
            let chevron = gtk::Image::from_icon_name("okp-go-next-symbolic");
            chevron.set_pixel_size(11);
            link_box.append(&chevron);
            link.set_child(Some(&link_box));
            if let Some(me) = self.me() {
                link.connect_clicked(move |_| me.show_current_album());
            }
            link
        });

        if layout.side_by_side {
            let spread = gtk::Box::new(gtk::Orientation::Horizontal, 56);
            spread.add_css_class("okp-now-spread");
            spread.set_halign(gtk::Align::Center);
            spread.set_valign(gtk::Align::Center);
            spread.set_margin_top(NAV_HEIGHT);
            spread.set_margin_start(48);
            spread.set_margin_end(48);
            art_frame.set_valign(gtk::Align::Center);
            spread.append(&art_frame);
            let text_w = (page_w - queue_w - art - 56 - 96).clamp(260, 560);
            let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
            text.add_css_class("okp-now-text");
            text.set_size_request(text_w, -1);
            text.set_valign(gtk::Align::Center);
            let (items, current) = crate::music_lane::music_queue(&self.state.borrow());
            let eyebrow = match (current, items.len()) {
                (Some(index), total) if total > 1 => {
                    format!("Now playing · {} of {total}", index + 1)
                }
                _ => "Now playing".to_owned(),
            };
            text.append(&label(&eyebrow, "okp-now-eyebrow"));
            title_label.set_xalign(0.0);
            title_label.set_wrap(true);
            title_label.set_wrap_mode(pango::WrapMode::WordChar);
            title_label.set_lines(3);
            title_label.set_ellipsize(pango::EllipsizeMode::End);
            text.append(&title_label);
            if let Some(artist_label) = artist_label {
                artist_label.set_xalign(0.0);
                text.append(&artist_label);
            }
            if let Some(link) = album_link {
                link.set_halign(gtk::Align::Start);
                text.append(&link);
            }
            let upcoming: Vec<usize> = current
                .map(|index| (index + 1..items.len()).collect())
                .unwrap_or_default();
            if layout.upcoming_rows > 0 && !upcoming.is_empty() {
                text.append(&label("Up next", "okp-now-next-heading"));
                for &index in upcoming.iter().take(layout.upcoming_rows) {
                    let row_title = self.queue_item_title(&albums, &items[index]);
                    let row = gtk::Button::new();
                    row.set_has_frame(false);
                    row.add_css_class("okp-now-next-row");
                    row.set_tooltip_text(Some(&row_title));
                    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                    let number = gtk::Label::new(Some(&(index + 1).to_string()));
                    number.set_width_chars(2);
                    number.set_xalign(1.0);
                    number.add_css_class("okp-music-track-number");
                    content.append(&number);
                    let name = label(&row_title, "okp-music-track-title");
                    name.set_hexpand(true);
                    name.set_xalign(0.0);
                    name.set_ellipsize(pango::EllipsizeMode::End);
                    content.append(&name);
                    row.set_child(Some(&content));
                    let state = Rc::clone(&self.state);
                    row.connect_clicked(move |_| crate::music_lane::jump_music(&state, index));
                    text.append(&row);
                }
                let more = upcoming.len().saturating_sub(layout.upcoming_rows);
                if more > 0 {
                    let rest = label(&format!("{more} more in Up Next"), "okp-now-next-more");
                    rest.set_xalign(0.0);
                    text.append(&rest);
                }
            } else if current.is_some() && upcoming.is_empty() && items.len() > 1 {
                let last = label("Last track in the queue", "okp-now-next-more");
                last.set_xalign(0.0);
                text.append(&last);
            }
            spread.append(&text);
            stage.add_overlay(&spread);
        } else {
            art_frame.set_halign(gtk::Align::Center);
            column.append(&art_frame);
            title_label.set_ellipsize(pango::EllipsizeMode::End);
            title_label.set_max_width_chars(36);
            column.append(&title_label);
            if let Some(artist_label) = artist_label {
                artist_label.set_max_width_chars(38);
                column.append(&artist_label);
            }
            if let Some(link) = album_link {
                link.set_halign(gtk::Align::Center);
                column.append(&link);
            }
            stage.add_overlay(&column);
        }
        self.now_host.append(&stage);
    }
}

/// A 24-pixel copy of the artwork for a colour wash: stretched over the page with linear
/// filtering it gives a smooth field of the cover's colours without any of its detail.
fn wash_texture(texture: &gdk::Texture) -> Option<gdk::Texture> {
    let bytes = texture.save_to_png_bytes();
    let loader = gtk::gdk_pixbuf::PixbufLoader::new();
    loader.write(&bytes).ok()?;
    loader.close().ok()?;
    let pixbuf = loader.pixbuf()?;
    let small = pixbuf.scale_simple(24, 24, gtk::gdk_pixbuf::InterpType::Hyper)?;
    Some(gdk::Texture::for_pixbuf(&small))
}

pub(crate) const MUSIC_CSS: &str = "
        /* OK Player III Music, Now Playing and the Music bar (music_view.rs). */
        .okp-music-grid-pane { padding: 60px 0 0 0; }
        .okp-music-source-switch { margin: 0 16px 12px 16px; }
        .okp-music-heading { font-size: 26px; font-weight: 700; letter-spacing: -0.02em; }
        entry.okp-music-search, .okp-music-search { margin: 0 16px 14px 16px; min-height: 34px; border-radius: 8px; }
        .okp-music-grid-host { padding: 4px 16px 24px 16px; }
        .okp-music-scroller, .okp-music-scroller > viewport { background: transparent; }
        button.okp-music-card-button {
            padding: 0; border: none; border-radius: 10px;
            background: transparent; box-shadow: none; outline: none;
            transition: transform 140ms ease;
        }
        button.okp-music-card-button:disabled { opacity: 0.72; }
        .okp-music-card-cover { border-radius: 10px; }
        .okp-music-card-title { font-size: 13.5px; font-weight: 600; margin-top: 8px; }
        .okp-music-card-byline { font-size: 12px; margin-top: 2px; font-feature-settings: 'tnum'; }
        /* Hover-only Play badge; stays visible with accent fill while actively playing. */
        button.okp-music-card-badge {
            min-width: 34px; min-height: 34px; padding: 0; border-radius: 999px;
            background: rgba(12, 14, 20, 0.78); color: #ffffff;
            border: 1px solid rgba(255, 255, 255, 0.22);
            box-shadow: 0 4px 12px rgba(0, 0, 0, 0.34);
            opacity: 0;
            transition: opacity 150ms ease, background-color 140ms ease;
        }
        .okp-music-card:hover button.okp-music-card-badge,
        button.okp-music-card-badge:focus-visible,
        button.okp-music-card-badge.is-playing { opacity: 1; }
        .okp-music-detail-pane { padding-top: 44px; }
        .okp-idle-canvas .okp-music-detail-pane.is-alone { border-left: none; }
        .okp-music-hero-backdrop { opacity: 0.26; }
        .okp-music-hero-row { margin: 24px 32px 22px 28px; }
        .okp-music-hero-cover { border-radius: 12px; box-shadow: 0 12px 32px rgba(0, 0, 0, 0.28); }
        .okp-music-album-title { font-size: 30px; font-weight: 700; letter-spacing: -0.025em; }
        .okp-music-album-title.is-narrow { font-size: 22px; }
        .okp-music-album-artist { font-size: 16.5px; font-weight: 600; margin-top: 2px; }
        .okp-music-album-summary { font-size: 12.5px; margin-top: 2px; font-feature-settings: 'tnum'; }
        .okp-music-genre-row { margin-top: 6px; }
        .okp-music-genre-chip { padding: 2px 9px; border-radius: 999px; font-size: 11px; font-weight: 600; }
        .okp-music-album-overview { font-size: 13px; margin-top: 8px; }
        .okp-music-cta-row { margin-top: 14px; }
        .okp-music-cta-row.is-below { margin: -6px 20px 18px 28px; }
        button.okp-music-play-album { min-height: 36px; min-width: 96px; padding: 0 18px; border-radius: 999px; font-weight: 650; font-size: 13.5px; border: none; box-shadow: none; transition: background-color 140ms ease; }
        button.okp-music-secondary-pill { min-height: 36px; padding: 0 14px; border-radius: 999px; font-weight: 600; font-size: 13px; border: none; box-shadow: none; transition: background-color 140ms ease; }
        button.okp-music-back { padding: 4px 10px; margin: 12px 0 0 16px; border: none; border-radius: 8px; font-weight: 600; font-size: 13.5px; background: transparent; box-shadow: none; }
        .okp-music-tracks { padding: 8px 32px 32px 24px; }
        button.okp-music-track { min-height: 46px; padding: 0 12px; border-radius: 9px; background: transparent; box-shadow: none; border: none; transition: background-color 140ms ease; }
        .okp-music-tracks.is-narrow button.okp-music-track { min-height: 45px; }
        .okp-music-track-number { font-size: 13px; min-width: 24px; font-feature-settings: 'tnum'; }
        .okp-music-track-title { font-size: 14.5px; font-weight: 500; }
        button.okp-music-track.is-current .okp-music-track-title { font-weight: 650; }
        .okp-music-track-duration { font-size: 13px; font-feature-settings: 'tnum'; }
        .okp-music-empty { padding: 40px 24px; }
        .okp-music-empty-badge { border-radius: 999px; }
        .is-light .okp-music-empty-badge { background: alpha(@okp_light_text, 0.055); border: 1px solid @okp_light_border_subtle; }
        .is-dark .okp-music-empty-badge { background: alpha(@okp_dark_text, 0.06); border: 1px solid @okp_dark_border_subtle; }
        .okp-music-empty-title { font-size: 17px; font-weight: 700; }
        .okp-music-empty-text { font-size: 13px; }

        .okp-now-column { margin-bottom: 8px; }
        .okp-now-art { border-radius: 14px; box-shadow: 0 14px 40px rgba(0, 0, 0, 0.30); margin-bottom: 24px; }
        .okp-now-title { font-size: 28px; font-weight: 700; letter-spacing: -0.02em; margin-bottom: 8px; }
        .okp-now-artist { font-size: 15px; margin-bottom: 6px; }
        button.okp-now-album-link { padding: 4px 8px; border: none; border-radius: 8px; font-size: 13px; background: transparent; box-shadow: none; }

        .okp-music-bar { padding: 8px 20px 6px 20px; }
        .okp-music-bar.is-narrow { padding: 8px 10px 6px 10px; }
        .okp-music-time { font-size: 11.5px; min-width: 30px; font-feature-settings: 'tnum'; }
        scale.okp-music-seek, scale.okp-music-volume { padding: 4px 0; }
        scale.okp-music-seek trough, scale.okp-music-volume trough { min-height: 4px; border: none; border-radius: 999px; }
        scale.okp-music-seek highlight, scale.okp-music-volume highlight { min-height: 4px; border: none; border-radius: 999px; margin: 0; min-width: 0; }
        scale.okp-music-seek slider, scale.okp-music-volume slider,
        scale.okp-music-seek slider:hover, scale.okp-music-volume slider:hover,
        scale.okp-music-seek slider:active, scale.okp-music-volume slider:active {
            min-width: 12px; min-height: 12px; margin: -4px; border-radius: 999px;
            background: #ffffff; box-shadow: 0 1px 3px rgba(0, 0, 0, 0.28); border: none;
        }
        button.okp-music-now-button, button.okp-music-show-album { padding: 4px 8px; border: none; border-radius: 8px; background: transparent; box-shadow: none; transition: background-color 140ms ease; }
        .is-light button.okp-music-now-button:hover, .is-light button.okp-music-show-album:hover { background: alpha(@okp_light_text, 0.05); }
        .is-dark button.okp-music-now-button:hover, .is-dark button.okp-music-show-album:hover { background: alpha(@okp_dark_text, 0.07); }
        button.okp-music-show-album { font-size: 13px; }
        .okp-music-bar-thumb { border-radius: 6px; }
        .okp-music-bar-title { font-size: 13.5px; font-weight: 600; }
        .okp-music-bar-artist { font-size: 12px; }
        button.okp-music-play { min-width: 40px; min-height: 40px; padding: 0; border-radius: 999px; border: none; box-shadow: none; transition: background-color 140ms ease; }
        button.okp-music-step { min-width: 32px; min-height: 32px; padding: 0; border: none; border-radius: 999px; background: transparent; box-shadow: none; transition: background-color 140ms ease; }
        .is-light button.okp-music-step:hover, .is-light button.okp-music-volume-button:hover { background: alpha(@okp_light_text, 0.06); }
        .is-dark button.okp-music-step:hover, .is-dark button.okp-music-volume-button:hover { background: alpha(@okp_dark_text, 0.08); }
        button.okp-music-volume-button { min-width: 28px; min-height: 28px; padding: 0; border: none; border-radius: 999px; background: transparent; box-shadow: none; transition: background-color 140ms ease; }
        menubutton.okp-music-speed > button { min-height: 28px; min-width: 34px; padding: 0 8px; border: none; border-radius: 8px; font-size: 12.5px; font-weight: 600; font-feature-settings: 'tnum'; background: transparent; box-shadow: none; transition: background-color 140ms ease; }
        .is-light menubutton.okp-music-speed > button { color: @okp_light_text; }
        .is-dark menubutton.okp-music-speed > button { color: @okp_dark_text; }
        .is-light menubutton.okp-music-speed > button:hover { background: alpha(@okp_light_text, 0.06); }
        .is-dark menubutton.okp-music-speed > button:hover { background: alpha(@okp_dark_text, 0.08); }
        .okp-music-volume-readout { font-size: 12px; font-weight: 600; font-feature-settings: 'tnum'; }
        button.toggle.okp-music-queue-button { padding: 4px 10px; border: none; border-radius: 8px; font-weight: 600; font-size: 13px; background: transparent; box-shadow: none; transition: background-color 140ms ease; }
        .okp-music-queue-drawer { min-width: 316px; padding-top: 44px; }
        .okp-music-queue-header { padding: 10px 14px 10px 16px; }
        .okp-music-queue-heading { font-size: 16px; font-weight: 700; }
        .okp-music-queue-subtitle { font-size: 12px; font-weight: 500; }
        .okp-music-queue-section { padding: 10px 14px 4px 14px; font-size: 11px; font-weight: 700; letter-spacing: 0.06em; }
        .okp-music-queue-list { padding: 0 8px 14px 8px; background: transparent; }
        .okp-music-queue-list row, .okp-music-queue-list > row:hover { background: transparent; padding: 0; }
        button.okp-music-queue-row { min-height: 38px; padding: 0 10px; border: none; border-radius: 8px; background: transparent; box-shadow: none; transition: background-color 140ms ease; }

        .is-dark .okp-music-detail-pane { border-left: 1px solid alpha(@okp_dark_border_subtle, 0.72); }
        .is-dark .okp-music-heading, .is-dark .okp-music-card-title, .is-dark .okp-music-album-title,
        .is-dark .okp-music-album-artist, .is-dark .okp-now-title, .is-dark .okp-music-bar-title,
        .is-dark .okp-music-track-title, .is-dark .okp-music-empty-title,
        .is-dark .okp-music-queue-heading { color: @okp_dark_text; }
        .is-dark .okp-music-card-byline, .is-dark .okp-music-album-summary, .is-dark .okp-music-track-number,
        .is-dark .okp-music-track-duration, .is-dark .okp-music-bar-artist, .is-dark .okp-music-time,
        .is-dark .okp-now-artist, .is-dark .okp-music-empty-text, .is-dark .okp-music-album-overview,
        .is-dark .okp-music-queue-subtitle, .is-dark .okp-music-queue-section { color: @okp_dark_text_muted; }
        .is-dark .okp-music-genre-chip { background: alpha(@okp_dark_text, 0.08); color: @okp_dark_text_muted; }
        .is-dark button.okp-music-secondary-pill { background: alpha(@okp_dark_text, 0.09); color: @okp_dark_text; }
        .is-dark button.okp-music-secondary-pill:hover { background: alpha(@okp_dark_text, 0.15); }
        .is-dark button.okp-music-back, .is-dark button.okp-music-show-album,
        .is-dark togglebutton.okp-music-queue-button,
        .is-dark button.toggle.okp-music-queue-button, .is-dark .okp-music-volume-readout, .is-dark button.okp-music-step,
        .is-dark button.okp-music-volume-button, .is-dark .okp-music-volume-icon, .is-dark .okp-music-track-hover-play { color: @okp_dark_text; }
        .is-dark button.toggle.okp-music-queue-button:checked { background: @okp_dark_selected; color: @okp_dark_accent_fg; }
        .is-dark .okp-music-queue-drawer { background: @okp_dark_surface; border-left: 1px solid @okp_dark_border_subtle; }
        .is-dark .okp-music-queue-header { border-bottom: 1px solid @okp_dark_border_subtle; }
        .is-dark button.okp-music-queue-row:hover { background: alpha(@okp_dark_text, 0.06); }
        .is-dark button.okp-music-queue-row.is-played .okp-music-track-title { color: @okp_dark_text_muted; }
        .is-dark entry.okp-music-search, .is-dark .okp-music-search { background: alpha(@okp_dark_surface_raised, 0.78); color: @okp_dark_text; border: 1px solid @okp_dark_border_subtle; }
        .is-dark entry.okp-music-search:focus-within, .is-dark .okp-music-search:focus-within { border-color: @okp_dark_focus; }
        .is-dark .okp-music-card-cover { border: 1px solid alpha(@okp_dark_text, 0.10); box-shadow: 0 4px 14px rgba(0, 0, 0, 0.34); }
        .is-dark .okp-music-card.is-selected .okp-music-card-cover { box-shadow: 0 0 0 2px @okp_dark_accent, 0 6px 16px rgba(0, 0, 0, 0.38); }
        .is-dark .okp-music-card.is-selected .okp-music-card-title { color: @okp_dark_accent_fg; }
        .is-dark .okp-music-card.is-current .okp-music-card-title { color: @okp_dark_accent_fg; }
        .is-dark button.okp-music-card-badge.is-playing { background: @okp_dark_accent; color: @okp_dark_on_accent; border-color: transparent; }
        .is-dark .okp-music-hero-scrim { background: linear-gradient(to bottom, alpha(@okp_dark_canvas, 0.24), @okp_dark_canvas 100%); }
        .is-dark button.okp-music-play-album { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .is-dark button.okp-music-play-album:hover { background: shade(@okp_dark_accent, 0.90); }
        .is-dark button.okp-music-track { border-bottom: 1px solid alpha(@okp_dark_border_subtle, 0.45); }
        .is-dark button.okp-music-track:hover { background: alpha(@okp_dark_text, 0.06); border-bottom-color: transparent; }
        .is-dark button.okp-music-track.is-current { background: alpha(@okp_dark_accent, 0.16); border-bottom-color: transparent; }
        .is-dark button.okp-music-track.is-current .okp-music-track-title,
        .is-dark .okp-music-track-wave { color: @okp_dark_accent_fg; }
        .is-dark .okp-music-bar { background: alpha(@okp_dark_canvas, 0.96); border-top: 1px solid @okp_dark_border_subtle; }
        .is-dark scale.okp-music-seek trough { background: alpha(@okp_dark_text_muted, 0.26); }
        .is-dark scale.okp-music-seek highlight { background: @okp_dark_accent; }
        .is-dark scale.okp-music-volume trough { background: alpha(@okp_dark_text_muted, 0.26); }
        .is-dark scale.okp-music-volume highlight { background: alpha(@okp_dark_text, 0.86); }
        .is-dark button.okp-music-play { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .is-dark button.okp-music-play:hover { background: shade(@okp_dark_accent, 0.90); }
        .is-dark button.okp-now-album-link { color: @okp_dark_link; }
        .is-dark .okp-now-page { background: radial-gradient(circle at 50% 42%, alpha(@okp_dark_surface_raised, 0.55), transparent 70%); }
        .is-dark button.okp-music-queue-row.is-current { background: alpha(@okp_dark_accent, 0.16); }
        .is-dark button.okp-music-queue-row.is-current .okp-music-track-title { color: @okp_dark_accent_fg; font-weight: 700; }

        .is-light .okp-music-detail-pane { border-left: 1px solid alpha(@okp_light_border_subtle, 0.72); }
        .is-light .okp-music-heading, .is-light .okp-music-card-title, .is-light .okp-music-album-title,
        .is-light .okp-music-album-artist, .is-light .okp-now-title, .is-light .okp-music-bar-title,
        .is-light .okp-music-track-title, .is-light .okp-music-empty-title,
        .is-light .okp-music-queue-heading { color: @okp_light_text; }
        .is-light .okp-music-card-byline, .is-light .okp-music-album-summary, .is-light .okp-music-track-number,
        .is-light .okp-music-track-duration, .is-light .okp-music-bar-artist, .is-light .okp-music-time,
        .is-light .okp-now-artist, .is-light .okp-music-empty-text, .is-light .okp-music-album-overview,
        .is-light .okp-music-queue-subtitle, .is-light .okp-music-queue-section { color: @okp_light_text_muted; }
        .is-light .okp-music-genre-chip { background: alpha(@okp_light_text, 0.07); color: @okp_light_text_muted; }
        .is-light button.okp-music-secondary-pill { background: alpha(@okp_light_text, 0.07); color: @okp_light_text; }
        .is-light button.okp-music-secondary-pill:hover { background: alpha(@okp_light_text, 0.12); }
        .is-light button.okp-music-back, .is-light button.okp-music-show-album,
        .is-light togglebutton.okp-music-queue-button,
        .is-light button.toggle.okp-music-queue-button, .is-light .okp-music-volume-readout, .is-light button.okp-music-step,
        .is-light button.okp-music-volume-button, .is-light .okp-music-volume-icon, .is-light .okp-music-track-hover-play { color: @okp_light_text; }
        .is-light button.toggle.okp-music-queue-button:checked { background: @okp_light_selected; color: @okp_light_link; }
        .is-light .okp-music-queue-drawer { background: @okp_light_surface; border-left: 1px solid @okp_light_border_subtle; }
        .is-light .okp-music-queue-header { border-bottom: 1px solid @okp_light_border_subtle; }
        .is-light button.okp-music-queue-row:hover { background: alpha(@okp_light_text, 0.05); }
        .is-light button.okp-music-queue-row.is-played .okp-music-track-title { color: @okp_light_text_muted; }
        .is-light entry.okp-music-search, .is-light .okp-music-search { background: @okp_light_surface_raised; color: @okp_light_text; border: 1px solid @okp_light_border_subtle; }
        .is-light entry.okp-music-search:focus-within, .is-light .okp-music-search:focus-within { border-color: @okp_light_focus; }
        .is-light .okp-music-card-cover { border: 1px solid alpha(@okp_light_text, 0.10); box-shadow: 0 3px 10px alpha(@okp_light_text, 0.10); }
        .is-light .okp-music-card.is-selected .okp-music-card-cover { box-shadow: 0 0 0 2px @okp_light_link, 0 5px 14px alpha(@okp_light_text, 0.12); }
        .is-light .okp-music-card.is-selected .okp-music-card-title { color: @okp_light_link; }
        .is-light .okp-music-card.is-current .okp-music-card-title { color: @okp_light_link; }
        .is-light button.okp-music-card-badge.is-playing { background: @okp_light_accent; color: @okp_light_on_accent; border-color: transparent; }
        .is-light .okp-music-hero-scrim { background: linear-gradient(to bottom, alpha(@okp_light_canvas, 0.22), @okp_light_canvas 100%); }
        .is-light button.okp-music-play-album { background: @okp_light_accent; color: @okp_light_on_accent; }
        .is-light button.okp-music-play-album:hover { background: @okp_light_accent_hover; }
        .is-light button.okp-music-track { border-bottom: 1px solid alpha(@okp_light_border_subtle, 0.55); }
        .is-light button.okp-music-track:hover { background: alpha(@okp_light_text, 0.045); border-bottom-color: transparent; }
        .is-light button.okp-music-track.is-current { background: @okp_light_selected; border-bottom-color: transparent; }
        .is-light button.okp-music-track.is-current .okp-music-track-title,
        .is-light .okp-music-track-wave { color: @okp_light_link; }
        .is-light .okp-music-bar { background: alpha(@okp_light_surface, 0.97); border-top: 1px solid @okp_light_border_subtle; }
        .is-light scale.okp-music-seek trough { background: alpha(@okp_light_text, 0.14); }
        .is-light scale.okp-music-seek highlight { background: @okp_light_accent; }
        .is-light scale.okp-music-volume trough { background: alpha(@okp_light_text, 0.14); }
        .is-light scale.okp-music-volume highlight { background: alpha(@okp_light_text, 0.78); }
        .is-light scale.okp-music-seek slider, .is-light scale.okp-music-volume slider { border: 1px solid alpha(@okp_light_text, 0.18); }
        .is-light button.okp-music-play { background: @okp_light_accent; color: @okp_light_on_accent; }
        .is-light button.okp-music-play:hover { background: @okp_light_accent_hover; }
        .is-light button.okp-now-album-link { color: @okp_light_accent; }
        .is-light .okp-now-page { background: radial-gradient(circle at 50% 42%, alpha(@okp_light_accent, 0.08), transparent 70%); }
        .is-light button.okp-music-queue-row.is-current { background: @okp_light_selected; }
        .is-light button.okp-music-queue-row.is-current .okp-music-track-title { color: @okp_light_link; font-weight: 700; }
";

fn album_detail_cta(album_is_current: bool, playing: bool) -> (&'static str, &'static str) {
    if album_is_current && playing {
        ("okp-media-playback-pause-symbolic", "Pause")
    } else if album_is_current {
        ("okp-media-playback-start-symbolic", "Resume")
    } else {
        ("okp-media-playback-start-symbolic", "Play")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn album_detail_cta_matches_live_playback_state() {
        assert_eq!(
            album_detail_cta(true, true),
            ("okp-media-playback-pause-symbolic", "Pause")
        );
        assert_eq!(
            album_detail_cta(true, false),
            ("okp-media-playback-start-symbolic", "Resume")
        );
        assert_eq!(
            album_detail_cta(false, true),
            ("okp-media-playback-start-symbolic", "Play")
        );
        assert_eq!(
            album_detail_cta(false, false),
            ("okp-media-playback-start-symbolic", "Play")
        );
    }

    #[test]
    fn one_album_alone_is_shown_without_a_grid_of_one() {
        assert!(lone_album(1, false, ""));
        assert!(lone_album(1, false, "  "));
        // A second album, a second source or a search in progress brings the grid back.
        assert!(!lone_album(2, false, ""));
        assert!(!lone_album(1, true, ""));
        assert!(!lone_album(1, false, "eve"));
        assert!(!lone_album(0, false, ""));
    }

    #[test]
    #[ignore = "needs a display server; run via scripts/smoke-linux-toast-behaviour.sh"]
    fn the_album_beside_the_grid_leaves_the_room_to_the_covers() {
        crate::tests::on_gtk_thread(|| {
            let window = gtk::ApplicationWindow::builder()
                .default_width(1536)
                .default_height(864)
                .build();
            let state = Rc::new(RefCell::new(PlayerState::default()));
            let surface = build_empty_surface(&window, state, Rc::new(StatusToast::new()));
            let music = &surface.music;
            let folder = tempfile::tempdir().unwrap();
            for album in 0..14 {
                let name =
                    format!("Satriani, Vai and Petrucci - An album with a long name, {album}");
                let album = folder.path().join(name);
                std::fs::create_dir(&album).unwrap();
                for song in 1..12 {
                    let name = format!("{song:02} A song with a name longer than the pane is.flac");
                    std::fs::write(album.join(name), "").unwrap();
                }
            }
            music
                .albums
                .replace(music_library::scan_library(folder.path()));
            assert_eq!(music.albums.borrow().len(), 14);
            music.scanned.set(true);
            music.revision.set(1);
            window.set_child(Some(surface.widget()));
            window.present();
            surface.show_music();
            music.render();
            crate::tests::settle_main_loop(40);
            let window_width = window.width();
            let detail = music.detail_pane.width();
            assert!((400..=460).contains(&detail), "{detail} of {window_width}");
            assert_eq!(music.grid_pane.width() + detail, window_width);
            let columns = music.grid_key.borrow().as_ref().unwrap().columns;
            assert!(columns >= 5, "{columns} covers in a row");
            let buttons = crate::tests::descendants_with_class(
                music.detail_pane.upcast_ref(),
                "okp-music-cta-row",
            );
            let place = buttons[0].compute_bounds(&music.detail_pane).unwrap();
            assert!(place.x() + place.width() <= detail as f32, "{place:?}");
            music.set_queue_open(true);
            crate::tests::settle_main_loop(60);
            let queue = music.queue_drawer_revealer.width();
            assert!(queue >= QUEUE_WIDTH);
            assert!(music.detail_pane.width() >= 400, "the album keeps its room");
            assert!(music.grid_pane.width() <= window_width - 400 - queue);
            window.close();
        });
    }
}
