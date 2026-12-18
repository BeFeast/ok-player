//! OK Player III Music and Now Playing pages, and the Music bar under them.
//!
//! Music browses the local library (okp-core `music_library`): an album grid with search
//! beside the selected album's tracks. Browsing never interrupts what plays; a track row or
//! Play album starts the Music lane (see `music_lane`), parking a film if one plays. The
//! Music bar is the single transport for the album, loaded or parked. Clicking the playing
//! track in the bar opens Now Playing: the artwork, title, artist and album, with the same
//! bar, where Show album returns to the album. Below 760 px wide one pane shows at a time
//! and the open artwork replaces the duplicate title in the bar.

use super::*;
use okp_core::media_lanes::MediaLane;
use okp_core::music_library::{self, MusicAlbum};

/// Below this window width Music shows one pane at a time.
pub(crate) const MUSIC_NARROW_WIDTH: i32 = 840;
const GRID_PAD: i32 = 16;
const GRID_GAP: i32 = 14;
const HERO_COVER: i32 = 186;
const NARROW_HERO_COVER: i32 = 116;
const BAR_HEIGHT: i32 = 82;
const NAV_HEIGHT: i32 = 42;

fn music_grid_pane_width(window_width: i32) -> i32 {
    ((f64::from(window_width) * 0.36).round() as i32).clamp(290, 620)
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
    revision: u64,
    query: String,
    selected: Option<String>,
    current: Option<PathBuf>,
    playing: bool,
    columns: i32,
    card: i32,
}

#[derive(Clone, Debug, PartialEq)]
struct DetailKey {
    revision: u64,
    selected: Option<String>,
    current: Option<PathBuf>,
    narrow: bool,
    playing: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct NowKey {
    current: Option<PathBuf>,
    revision: u64,
    width: i32,
    height: i32,
}

pub(crate) struct MusicSurface {
    window: gtk::ApplicationWindow,
    state: Rc<RefCell<PlayerState>>,
    pub(crate) music_page: gtk::Box,
    pub(crate) now_page: gtk::Box,
    pub(crate) bar: gtk::Box,
    grid_pane: gtk::Box,
    grid_host: gtk::Box,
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
    bar_thumb_frame: gtk::Box,
    bar_thumb: gtk::Picture,
    bar_thumb_path: RefCell<Option<PathBuf>>,
    bar_title: gtk::Label,
    bar_artist: gtk::Label,
    bar_show_album: gtk::Button,
    bar_play: gtk::Button,
    bar_prev: gtk::Button,
    bar_next: gtk::Button,
    bar_volume_button: gtk::Button,
    bar_volume_icon: gtk::Image,
    bar_volume_scale: gtk::Scale,
    bar_volume_label: gtk::Label,
    updating_volume: Rc<Cell<bool>>,
    queue_button: gtk::ToggleButton,
    bar_queue_label: gtk::Label,
    queue_drawer_revealer: gtk::Revealer,
    queue_drawer_subtitle: gtk::Label,
    queue_drawer_close: gtk::Button,
    queue_list: gtk::ListBox,
    albums: RefCell<Vec<MusicAlbum>>,
    revision: Cell<u64>,
    scanning: Cell<bool>,
    scanned: Cell<bool>,
    selected: RefCell<Option<String>>,
    narrow_shows_grid: Cell<bool>,
    showing_now: Cell<bool>,
    grid_key: RefCell<Option<GridKey>>,
    detail_key: RefCell<Option<DetailKey>>,
    now_key: RefCell<Option<NowKey>>,
    queue_key: RefCell<Option<MusicQueueView>>,
    now_playing: RefCell<Option<MusicNow>>,
    nav: RefCell<Option<MusicNavigator>>,
    weak_self: RefCell<std::rc::Weak<MusicSurface>>,
}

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

fn rounded_picture(path: Option<&Path>, size: i32, class: &str) -> gtk::Box {
    let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    frame.add_css_class(class);
    frame.set_overflow(gtk::Overflow::Hidden);
    frame.set_size_request(size, size);
    frame.set_hexpand(false);
    frame.set_vexpand(false);
    frame.set_halign(gtk::Align::Start);
    frame.set_valign(gtk::Align::Start);
    if let Some(texture) = path.and_then(|path| cover_texture(path, size)) {
        let picture = gtk::Picture::new();
        picture.set_content_fit(gtk::ContentFit::Cover);
        picture.set_size_request(size, size);
        picture.set_paintable(Some(&texture));
        frame.append(&picture);
    } else {
        frame.add_css_class("is-placeholder");
        let art = gtk::DrawingArea::new();
        art.set_content_width(size);
        art.set_content_height(size);
        art.set_draw_func(move |_area, cr, w, h| {
            let wf = f64::from(w);
            let hf = f64::from(h);
            let c_top = crate::palette::active_surface_color("surfaceRaised").unit();
            let c_bot = crate::palette::active_surface_color("selected").unit();
            let c_accent = crate::palette::active_surface_color("accent").unit();
            let grad = cairo::LinearGradient::new(0.0, 0.0, wf, hf);
            grad.add_color_stop_rgb(0.0, c_top.0, c_top.1, c_top.2);
            grad.add_color_stop_rgb(1.0, c_bot.0, c_bot.1, c_bot.2);
            let _ = cr.set_source(&grad);
            cr.paint().ok();

            cr.set_source_rgba(c_accent.0, c_accent.1, c_accent.2, 0.42);
            let cx = wf / 2.0;
            let cy = hf / 2.0;
            let s = (wf.min(hf) * 0.20).max(9.0);
            // Delicate beamed eighth-note vector emblem
            cr.arc(
                cx - s * 0.35,
                cy + s * 0.45,
                s * 0.22,
                0.0,
                std::f64::consts::TAU,
            );
            let _ = cr.fill();
            cr.arc(
                cx + s * 0.45,
                cy + s * 0.32,
                s * 0.22,
                0.0,
                std::f64::consts::TAU,
            );
            let _ = cr.fill();
            cr.set_line_width((s * 0.11).max(1.5));
            cr.set_line_cap(cairo::LineCap::Round);
            cr.move_to(cx - s * 0.16, cy + s * 0.42);
            cr.line_to(cx - s * 0.16, cy - s * 0.45);
            cr.line_to(cx + s * 0.64, cy - s * 0.58);
            cr.line_to(cx + s * 0.64, cy + s * 0.29);
            let _ = cr.stroke();
        });
        frame.append(&art);
    }
    frame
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

fn clear_box(host: &gtk::Box) {
    while let Some(child) = host.first_child() {
        host.remove(&child);
    }
}

impl MusicSurface {
    pub(crate) fn new(
        window: &gtk::ApplicationWindow,
        state: Rc<RefCell<PlayerState>>,
    ) -> Rc<Self> {
        // Music page: grid pane | detail pane.
        let music_page = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        music_page.add_css_class("okp-music-page");
        music_page.set_hexpand(true);
        music_page.set_vexpand(true);

        let grid_pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
        grid_pane.add_css_class("okp-music-grid-pane");
        grid_pane.set_vexpand(true);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.add_css_class("okp-music-header");
        let heading = label("Music", "okp-music-heading");
        heading.set_hexpand(true);
        header.append(&heading);
        let albums_label = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        albums_label.add_css_class("okp-music-albums-toggle");
        let albums_icon = gtk::Image::from_icon_name("okp-image-x-generic-symbolic");
        albums_icon.set_pixel_size(14);
        albums_label.append(&albums_icon);
        albums_label.append(&gtk::Label::new(Some("Albums")));
        albums_label.set_valign(gtk::Align::Center);
        header.append(&albums_label);
        grid_pane.append(&header);
        let search = crate::chrome_icons::chrome_search_entry();
        search.set_placeholder_text(Some("Search albums and artists"));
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

        // Now Playing page: centered artwork stage beside optional docked Up Next drawer.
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

        // Music bar.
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
        controls_row.add_css_class("okp-music-controls-row");
        let start_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        start_box.set_valign(gtk::Align::Center);
        let bar_info = gtk::Button::new();
        bar_info.set_has_frame(false);
        bar_info.add_css_class("okp-music-now-button");
        bar_info.set_tooltip_text(Some("Now Playing"));
        let info_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let bar_thumb_frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
        bar_thumb_frame.add_css_class("okp-music-bar-thumb");
        bar_thumb_frame.set_overflow(gtk::Overflow::Hidden);
        bar_thumb_frame.set_size_request(44, 44);
        bar_thumb_frame.set_valign(gtk::Align::Center);
        let bar_thumb = gtk::Picture::new();
        bar_thumb.set_content_fit(gtk::ContentFit::Cover);
        bar_thumb.set_size_request(44, 44);
        bar_thumb_frame.append(&bar_thumb);
        info_box.append(&bar_thumb_frame);
        let info_text = gtk::Box::new(gtk::Orientation::Vertical, 1);
        info_text.set_valign(gtk::Align::Center);
        let bar_title = label("", "okp-music-bar-title");
        bar_title.set_max_width_chars(24);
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

        let end = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        end.set_valign(gtk::Align::Center);
        let bar_volume_icon = gtk::Image::from_icon_name("okp-audio-volume-high-symbolic");
        bar_volume_icon.set_pixel_size(16);
        bar_volume_icon.add_css_class("okp-music-volume-icon");
        let bar_volume_button = gtk::Button::new();
        bar_volume_button.set_has_frame(false);
        bar_volume_button.add_css_class("okp-music-volume-button");
        bar_volume_button.set_tooltip_text(Some("Mute / Unmute"));
        bar_volume_button.set_child(Some(&bar_volume_icon));
        let bar_volume_scale =
            gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 130.0, 1.0);
        bar_volume_scale.set_draw_value(false);
        bar_volume_scale.set_size_request(116, -1);
        bar_volume_scale.add_css_class("okp-music-volume");
        let bar_volume_label = label("100%", "okp-music-volume-readout");
        bar_volume_label.set_width_chars(4);
        bar_volume_label.set_xalign(1.0);
        let queue_button = gtk::ToggleButton::new();
        queue_button.add_css_class("okp-music-queue-button");
        queue_button.set_has_frame(false);
        queue_button.set_tooltip_text(Some("Up Next"));
        let queue_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let queue_icon = gtk::Image::from_icon_name("okp-view-list-symbolic");
        queue_icon.set_pixel_size(16);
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
        queue_drawer.set_size_request(316, -1);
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

        end.append(&bar_volume_button);
        end.append(&bar_volume_scale);
        end.append(&bar_volume_label);
        end.append(&queue_button);
        controls_row.set_end_widget(Some(&end));
        bar.append(&controls_row);

        let surface = Rc::new(Self {
            window: window.clone(),
            state,
            music_page,
            now_page,
            bar,
            grid_pane,
            grid_host,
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
            bar_thumb_path: RefCell::new(None),
            bar_title,
            bar_artist,
            bar_show_album,
            bar_play,
            bar_prev,
            bar_next,
            bar_volume_button,
            bar_volume_icon,
            bar_volume_scale,
            bar_volume_label,
            updating_volume: Rc::new(Cell::new(false)),
            queue_button,
            bar_queue_label,
            queue_drawer_revealer,
            queue_drawer_subtitle,
            queue_drawer_close,
            queue_list,
            albums: RefCell::new(Vec::new()),
            revision: Cell::new(0),
            scanning: Cell::new(false),
            scanned: Cell::new(false),
            selected: RefCell::new(None),
            narrow_shows_grid: Cell::new(false),
            showing_now: Cell::new(false),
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
                if !crate::music_lane::step_music(&me.state, -1) {
                    crate::music_lane::toggle_music(&me.state);
                }
                me.refresh_after_action();
            });
        }
        {
            let me = Rc::clone(&me);
            self.bar_next.connect_clicked(move |_| {
                if !crate::music_lane::step_music(&me.state, 1) {
                    crate::music_lane::toggle_music(&me.state);
                }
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
            self.bar_volume_button.connect_clicked(move |_| {
                crate::playback::toggle_volume_mute(&me.state);
                me.refresh_after_action();
            });
        }
        {
            let me = Rc::clone(&me);
            self.bar_volume_scale.connect_value_changed(move |scale| {
                if !me.updating_volume.get() {
                    crate::playback::set_volume_from_ui(&me.state, scale.value());
                    me.refresh_after_action();
                }
            });
        }
        {
            let me = Rc::clone(&me);
            self.queue_button.connect_toggled(move |button| {
                let open = button.is_active();
                me.sync_queue_drawer_dock();
                me.queue_drawer_revealer.set_visible(open);
                me.queue_drawer_revealer.set_reveal_child(open);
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
            let albums = gtk::gio::spawn_blocking(move || music_library::scan_library(&root))
                .await
                .unwrap_or_default();
            me.scanning.set(false);
            me.scanned.set(true);
            if *me.albums.borrow() != albums {
                *me.albums.borrow_mut() = albums;
                me.revision.set(me.revision.get() + 1);
            }
            me.update();
        });
    }

    /// Read the library now, on this thread (startup scenes need it before the first frame).
    pub(crate) fn scan_now(&self) {
        if let Some(root) = music_library_root() {
            *self.albums.borrow_mut() = music_library::scan_library(&root);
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

    pub(crate) fn first_album(&self) -> Option<MusicAlbum> {
        self.albums.borrow().first().cloned()
    }

    pub(crate) fn set_showing_now(&self, now: bool) {
        self.showing_now.set(now);
        self.sync_queue_drawer_dock();
        self.update();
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
        if let Some(path) = current
            && let Some((album, _)) = music_library::locate_track(&self.albums.borrow(), &path)
        {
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

    fn update_bar(&self, now: Option<&MusicNow>) {
        let (width, _) = self.window_size();
        let narrow = width < MUSIC_NARROW_WIDTH;
        let showing_now = self.showing_now.get();
        let located = now.and_then(|now| {
            music_library::locate_track(&self.albums.borrow(), &now.path)
                .map(|(album, index)| (album.clone(), index))
        });
        let (title, artist, cover) = match (&located, now) {
            (Some((album, index)), _) => (
                album.tracks[*index].title.clone(),
                album.artist.clone().unwrap_or_default(),
                album.cover.clone(),
            ),
            (None, Some(now)) => (
                crate::music_lane::display_title(
                    &now.path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
                String::new(),
                None,
            ),
            (None, None) => (String::new(), String::new(), None),
        };
        self.bar_title.set_text(&title);
        self.bar_artist.set_text(&artist);
        self.bar_artist.set_visible(!artist.is_empty());
        if *self.bar_thumb_path.borrow() != cover {
            let texture = cover.as_deref().and_then(|path| cover_texture(path, 44));
            self.bar_thumb.set_paintable(texture.as_ref());
            *self.bar_thumb_path.borrow_mut() = cover.clone();
        }
        // In Now Playing the artwork above already names the track: the bar offers the way
        // back to the album instead. Narrow bars drop the thumbnail.
        self.bar_info.set_visible(!showing_now && now.is_some());
        self.bar_show_album
            .set_visible(showing_now && now.is_some());
        self.bar_thumb_frame.set_visible(!narrow && cover.is_some());
        self.bar_title
            .set_max_width_chars(if narrow { 13 } else { 24 });
        self.bar_artist
            .set_max_width_chars(if narrow { 13 } else { 24 });
        self.bar_volume_scale.set_visible(!narrow);
        self.bar_volume_label.set_visible(!narrow);
        self.bar_queue_label.set_visible(!narrow);
        if narrow {
            self.bar.add_css_class("is-narrow");
        } else {
            self.bar.remove_css_class("is-narrow");
        }

        let (position, duration, paused) = now
            .map(|now| (now.position, now.duration, now.paused))
            .unwrap_or((0.0, 0.0, true));
        let duration = if duration > 0.0 {
            duration
        } else {
            located
                .as_ref()
                .and_then(|(album, index)| album.tracks[*index].duration)
                .unwrap_or(0.0)
        };
        self.bar_elapsed.set_text(&music_library::format_clock(
            position.min(duration.max(position)),
        ));
        self.bar_duration
            .set_text(&music_library::format_clock(duration));
        self.updating_seek.set(true);
        self.bar_seek.set_range(0.0, duration.max(1.0));
        self.bar_seek.set_value(position);
        self.updating_seek.set(false);
        self.bar_seek.set_sensitive(now.is_some_and(|now| now.live));
        let playing = now.is_some_and(|now| now.live && !now.paused);
        self.bar_play.set_icon_name(if playing {
            "okp-media-playback-pause-symbolic"
        } else {
            "okp-media-playback-start-symbolic"
        });
        self.bar_play
            .set_tooltip_text(Some(if playing { "Pause" } else { "Play" }));
        let _ = paused;
        self.bar_prev.set_sensitive(now.is_some());
        self.bar_next.set_sensitive(now.is_some());
        self.bar_play.set_sensitive(now.is_some());

        let (volume, muted) = {
            let state = self.state.borrow();
            let vol = state
                .mpv
                .as_ref()
                .and_then(|mpv| mpv.observed_playback_state().volume)
                .unwrap_or_else(|| state.settings.volume());
            (vol, state.volume_state.is_muted())
        };
        self.updating_volume.set(true);
        self.bar_volume_scale.set_value(volume.clamp(0.0, 130.0));
        self.updating_volume.set(false);
        self.bar_volume_label.set_text(&if muted {
            "Mute".to_owned()
        } else {
            format!("{}%", volume.round() as i64)
        });
        self.bar_volume_icon
            .set_icon_name(Some(if muted || volume <= 0.0 {
                "okp-audio-volume-muted-symbolic"
            } else if volume < 50.0 {
                "okp-audio-volume-low-symbolic"
            } else {
                "okp-audio-volume-high-symbolic"
            }));
        self.update_queue();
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
            let title = match item {
                PlaylistItem::Local(path) => music_library::locate_track(&albums, path)
                    .map(|(album, i)| album.tracks[i].title.clone())
                    .unwrap_or_else(|| item.display_name()),
                PlaylistItem::Url(_) => self
                    .state
                    .borrow()
                    .playlist
                    .entry_title(item)
                    .unwrap_or_else(|| item.display_name()),
            };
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
            row_title.set_hexpand(true);
            content.append(&row_title);
            row.set_child(Some(&content));
            let state = Rc::clone(&self.state);
            row.connect_clicked(move |_| {
                if !crate::music_lane::jump_music(&state, index) {
                    crate::music_lane::toggle_music(&state);
                }
            });
            self.queue_list.append(&row);
        }
        if items.is_empty() {
            let empty = label("Nothing queued", "okp-music-empty-text");
            empty.set_margin_top(24);
            empty.set_margin_start(8);
            self.queue_list.append(&empty);
        }
    }

    fn selected_album(&self, current: Option<&Path>) -> Option<MusicAlbum> {
        let albums = self.albums.borrow();
        let selected = self.selected.borrow().clone();
        if let Some(id) = selected
            && let Some(album) = albums.iter().find(|album| album.id == id)
        {
            return Some(album.clone());
        }
        if let Some(path) = current
            && let Some((album, _)) = music_library::locate_track(&albums, path)
        {
            return Some(album.clone());
        }
        albums.first().cloned()
    }

    fn render(&self) {
        let (width, height) = self.window_size();
        let narrow = width < MUSIC_NARROW_WIDTH;
        let now = self.now_playing.borrow().clone();
        let current = now.as_ref().map(|now| now.path.clone());
        let playing = now.as_ref().is_some_and(|now| now.live && !now.paused);
        let selected = self.selected_album(current.as_deref());
        let selected_id = selected.as_ref().map(|album| album.id.clone());

        // Narrow: one pane. Also hide the album grid when the queue drawer is open below 1160px.
        let queue_open = self.queue_drawer_revealer.reveals_child();
        let hide_grid_for_queue = !narrow && queue_open && width < 1160;
        let show_grid =
            !hide_grid_for_queue && (!narrow || self.narrow_shows_grid.get() || selected.is_none());
        let show_detail = !narrow || !show_grid;
        let grid_w = music_grid_pane_width(width);
        self.grid_pane.set_visible(show_grid);
        self.detail_pane.set_visible(show_detail);
        let pane_width = if narrow { width } else { grid_w };
        self.grid_pane
            .set_size_request(if narrow { -1 } else { grid_w }, -1);
        self.grid_pane.set_hexpand(narrow);
        let pad = if narrow { 20 } else { GRID_PAD };
        let columns = 2;
        let card = (pane_width - 2 * pad - GRID_GAP * (columns - 1) - 24) / columns;

        let grid_key = GridKey {
            revision: self.revision.get(),
            query: self.search.text().to_string(),
            selected: selected_id.clone(),
            current: current.clone(),
            playing,
            columns,
            card,
        };
        if show_grid && self.grid_key.borrow().as_ref() != Some(&grid_key) {
            *self.grid_key.borrow_mut() = Some(grid_key.clone());
            self.build_grid(&grid_key, current.as_deref());
        }

        let detail_key = DetailKey {
            revision: self.revision.get(),
            selected: selected_id,
            current: current.clone(),
            narrow,
            playing,
        };
        if show_detail && self.detail_key.borrow().as_ref() != Some(&detail_key) {
            *self.detail_key.borrow_mut() = Some(detail_key);
            self.build_detail(
                selected.as_ref(),
                current.as_deref(),
                narrow,
                playing,
                width,
            );
        }

        let now_key = NowKey {
            current,
            revision: self.revision.get(),
            width,
            height,
        };
        if self.showing_now.get() && self.now_key.borrow().as_ref() != Some(&now_key) {
            *self.now_key.borrow_mut() = Some(now_key);
            self.build_now(width, height);
        }
    }

    fn build_grid(&self, key: &GridKey, current: Option<&Path>) {
        clear_box(&self.grid_host);
        let albums = self.albums.borrow();
        let visible: Vec<&MusicAlbum> = albums
            .iter()
            .filter(|album| album.matches(&key.query))
            .collect();
        if visible.is_empty() {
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
            let (title, body) = if albums.is_empty() {
                (
                    "No albums yet",
                    music_library_root()
                        .map(|root| format!("Add album folders to {}", root.display()))
                        .unwrap_or_else(|| "Add album folders to your Music folder".to_owned()),
                )
            } else {
                (
                    "No matching albums",
                    "Try another album or artist".to_owned(),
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
        let grid = gtk::Grid::new();
        grid.add_css_class("okp-music-grid");
        grid.set_column_spacing(GRID_GAP as u32);
        grid.set_row_spacing(16);
        for (index, album) in visible.iter().enumerate() {
            let card = self.album_card(
                album,
                key.card,
                current,
                key.playing,
                key.selected.as_deref(),
            );
            grid.attach(
                &card,
                (index as i32) % key.columns,
                (index as i32) / key.columns,
                1,
                1,
            );
        }
        self.grid_host.append(&grid);
    }

    fn album_card(
        &self,
        album: &MusicAlbum,
        size: i32,
        current: Option<&Path>,
        playing: bool,
        selected: Option<&str>,
    ) -> gtk::Widget {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
        card.add_css_class("okp-music-card");
        let holds_current = current.is_some_and(|path| album.track_index(path).is_some());
        if Some(album.id.as_str()) == selected {
            card.add_css_class("is-selected");
        }
        if holds_current {
            card.add_css_class("is-current");
        }
        let overlay = gtk::Overlay::new();
        let cover = rounded_picture(album.cover.as_deref(), size, "okp-music-card-cover");
        let select = gtk::Button::new();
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
        overlay.add_overlay(&badge);
        card.append(&overlay);
        let title = label(&album.title, "okp-music-card-title");
        title.set_margin_start(6);
        title.set_max_width_chars(1);
        title.set_size_request(size, -1);
        card.append(&title);
        let byline = label(&album.byline(), "okp-music-card-byline");
        byline.set_margin_start(6);
        byline.set_max_width_chars(1);
        byline.set_size_request(size, -1);
        card.append(&byline);

        if let Some(me) = self.me() {
            let id = album.id.clone();
            let select_me = Rc::clone(&me);
            select.connect_clicked(move |_| {
                *select_me.selected.borrow_mut() = Some(id.clone());
                select_me.narrow_shows_grid.set(false);
                select_me.render();
            });
            let album = album.clone();
            badge.connect_clicked(move |_| {
                if holds_current {
                    crate::music_lane::toggle_music(&me.state);
                } else {
                    *me.selected.borrow_mut() = Some(album.id.clone());
                    crate::music_lane::play_album_track(&me.state, &album, 0, 0.0);
                }
                me.update();
            });
        }
        card.upcast()
    }

    fn build_detail(
        &self,
        album: Option<&MusicAlbum>,
        current: Option<&Path>,
        narrow: bool,
        playing: bool,
        width: i32,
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
            icon.set_pixel_size(36);
            icon.add_css_class("okp-music-empty-text");
            icon.set_hexpand(true);
            icon.set_halign(gtk::Align::Center);
            icon.set_valign(gtk::Align::Center);
            badge.append(&icon);
            empty.append(&badge);
            let title = label("Your Music library is ready", "okp-music-empty-title");
            title.set_halign(gtk::Align::Center);
            empty.append(&title);
            let body = label(
                "Open an audio folder or connect Jellyfin in Library to browse albums here.",
                "okp-music-empty-text",
            );
            body.set_wrap(true);
            body.set_justify(gtk::Justification::Center);
            body.set_max_width_chars(42);
            body.set_halign(gtk::Align::Center);
            empty.append(&body);
            self.detail_host.set_vexpand(true);
            self.detail_host.append(&empty);
            return;
        };
        let hero_height = if narrow { 220 } else { 248 };
        let hero = gtk::Overlay::new();
        hero.add_css_class("okp-music-hero");
        hero.set_overflow(gtk::Overflow::Hidden);
        let backdrop = gtk::Picture::new();
        backdrop.add_css_class("okp-music-hero-backdrop");
        backdrop.set_content_fit(gtk::ContentFit::Cover);
        backdrop.set_can_shrink(true);
        backdrop.set_size_request(-1, hero_height);
        if let Some(cover) = album.cover.as_deref().filter(|path| path.is_file()) {
            backdrop.set_filename(Some(cover));
        }
        hero.set_child(Some(&backdrop));
        let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
        scrim.add_css_class("okp-music-hero-scrim");
        hero.add_overlay(&scrim);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.set_valign(gtk::Align::Start);
        if narrow {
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
        let row = gtk::Box::new(gtk::Orientation::Horizontal, if narrow { 18 } else { 20 });
        row.add_css_class("okp-music-hero-row");
        let cover_size = if narrow {
            NARROW_HERO_COVER
        } else {
            HERO_COVER
        };
        row.append(&rounded_picture(
            album.cover.as_deref(),
            cover_size,
            "okp-music-hero-cover",
        ));
        let info = gtk::Box::new(gtk::Orientation::Vertical, 2);
        info.set_valign(gtk::Align::Center);
        info.set_hexpand(true);
        let title = label(&album.title, "okp-music-album-title");
        title.set_wrap(true);
        title.set_wrap_mode(pango::WrapMode::WordChar);
        title.set_lines(2);
        if narrow {
            title.add_css_class("is-narrow");
        }
        info.append(&title);
        if let Some(artist) = &album.artist {
            info.append(&label(artist, "okp-music-album-artist"));
        }
        info.append(&label(&album.summary(), "okp-music-album-summary"));
        let play = gtk::Button::new();
        play.add_css_class("okp-music-play-album");
        play.set_halign(gtk::Align::Start);
        let play_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let play_icon = gtk::Image::from_icon_name("okp-media-playback-start-symbolic");
        play_icon.set_pixel_size(13);
        play_box.append(&play_icon);
        play_box.append(&gtk::Label::new(Some("Play album")));
        play.set_child(Some(&play_box));
        if let Some(me) = self.me() {
            let album = album.clone();
            play.connect_clicked(move |_| {
                crate::music_lane::play_album_track(&me.state, &album, 0, 0.0);
                me.update();
            });
        }
        info.append(&play);
        row.append(&info);
        content.append(&row);
        hero.add_overlay(&content);
        self.detail_host.append(&hero);

        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        list.add_css_class("okp-music-tracks");
        if narrow {
            list.add_css_class("is-narrow");
        }
        let current_index = current.and_then(|path| album.track_index(path));
        for (index, track) in album.tracks.iter().enumerate() {
            if index > 0 {
                list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            }
            let row = gtk::Button::new();
            row.set_has_frame(false);
            row.add_css_class("okp-music-track");
            let is_current = current_index == Some(index);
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
                        [0.35, 0.7, 1.0, 0.55, 0.85, 0.4]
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
                let number = gtk::Label::new(Some(
                    &track
                        .number
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| (index + 1).to_string()),
                ));
                number.set_width_chars(2);
                number.set_xalign(0.5);
                number.add_css_class("okp-music-track-number");
                content.append(&number);
            }
            let title = label(&track.title, "okp-music-track-title");
            title.set_hexpand(true);
            content.append(&title);
            let duration = gtk::Label::new(Some(
                &track
                    .duration
                    .map(music_library::format_clock)
                    .unwrap_or_default(),
            ));
            duration.add_css_class("okp-music-track-duration");
            content.append(&duration);
            row.set_child(Some(&content));
            if let Some(me) = self.me() {
                let album = album.clone();
                row.connect_clicked(move |_| {
                    if is_current {
                        crate::music_lane::toggle_music(&me.state);
                    } else {
                        crate::music_lane::play_album_track(&me.state, &album, index, 0.0);
                    }
                    me.update();
                });
            }
            list.append(&row);
        }
        self.detail_host.append(&list);
        let _ = width;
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
        let art = (width - queue_w - 92)
            .min(content_height - 176)
            .clamp(120, 420);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.add_css_class("okp-now-column");
        column.set_halign(gtk::Align::Center);
        column.set_valign(gtk::Align::Center);
        column.set_vexpand(true);
        let Some(now) = now else {
            let badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            badge.add_css_class("okp-music-empty-badge");
            badge.set_size_request(88, 88);
            badge.set_halign(gtk::Align::Center);
            badge.set_margin_bottom(14);
            let icon = gtk::Image::from_icon_name("okp-audio-x-generic-symbolic");
            icon.set_pixel_size(40);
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
        let (title, artist, cover, album_title) = match located {
            Some((album, index)) => (
                album.tracks[index].title.clone(),
                album.artist.clone().unwrap_or_default(),
                album.cover.clone(),
                Some(album.title.clone()),
            ),
            None => (
                crate::music_lane::display_title(
                    &now.path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
                String::new(),
                None,
                None,
            ),
        };
        let art_frame = rounded_picture(cover.as_deref(), art, "okp-now-art");
        art_frame.set_halign(gtk::Align::Center);
        column.append(&art_frame);
        let title_label = gtk::Label::new(Some(&title));
        title_label.add_css_class("okp-now-title");
        title_label.set_ellipsize(pango::EllipsizeMode::End);
        title_label.set_max_width_chars(36);
        column.append(&title_label);
        if !artist.is_empty() {
            let artist_label = gtk::Label::new(Some(&artist));
            artist_label.add_css_class("okp-now-artist");
            artist_label.set_ellipsize(pango::EllipsizeMode::End);
            artist_label.set_max_width_chars(38);
            column.append(&artist_label);
        }
        if let Some(album_title) = album_title {
            let link = gtk::Button::new();
            link.set_has_frame(false);
            link.add_css_class("okp-now-album-link");
            link.set_halign(gtk::Align::Center);
            let link_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            link_box.append(&gtk::Label::new(Some(&album_title)));
            let chevron = gtk::Image::from_icon_name("okp-go-next-symbolic");
            chevron.set_pixel_size(11);
            link_box.append(&chevron);
            link.set_child(Some(&link_box));
            if let Some(me) = self.me() {
                link.connect_clicked(move |_| me.show_current_album());
            }
            column.append(&link);
        }
        self.now_host.append(&column);
    }
}

pub(crate) const MUSIC_CSS: &str = "
        /* OK Player III Music, Now Playing and the Music bar (music_view.rs). */
        .okp-music-grid-pane { padding: 12px 0 0 0; }
        .okp-music-header { padding: 4px 16px 10px 16px; }
        .okp-music-heading { font-size: 26px; font-weight: 800; }
        .okp-music-albums-toggle { font-size: 14px; font-weight: 650; }
        entry.okp-music-search, .okp-music-search { margin: 0 16px 14px 16px; min-height: 32px; border-radius: 8px; }
        .okp-music-grid-host { padding: 4px 16px 16px 16px; }
        .okp-music-scroller, .okp-music-scroller > viewport { background: transparent; }
        button.okp-music-card-button {
            padding: 6px; border: none; border-radius: 14px;
            background: transparent; box-shadow: none;
            transition: background-color 140ms ease;
        }
        .is-light button.okp-music-card-button:hover { background: alpha(@okp_light_text, 0.05); }
        .is-dark button.okp-music-card-button:hover { background: alpha(@okp_dark_text, 0.06); }
        button.okp-music-card-button:disabled { opacity: 0.72; }
        .okp-music-card-cover { border-radius: 10px; }
        .okp-music-card.is-selected .okp-music-card-cover { outline: none; }
        .okp-music-card-title { font-size: 13.5px; font-weight: 600; margin-top: 6px; }
        .okp-music-card-byline { font-size: 12px; margin-top: 2px; font-feature-settings: 'tnum'; }
        button.okp-music-card-badge {
            min-width: 34px; min-height: 34px; padding: 0; border-radius: 999px;
            background: rgba(0, 0, 0, 0.72); color: #ffffff; border: 1px solid rgba(255, 255, 255, 0.24);
            box-shadow: 0 4px 12px rgba(0, 0, 0, 0.30);
            transition: background-color 140ms ease, transform 140ms ease;
        }
        button.okp-music-card-badge:hover { transform: scale(1.06); }
        .okp-music-hero-scrim { }
        .okp-music-hero-backdrop { opacity: 0.22; }
        .okp-music-hero-row { margin: 22px 22px 18px 22px; }
        .okp-music-hero-cover { border-radius: 10px; box-shadow: 0 8px 22px rgba(0, 0, 0, 0.28); }
        .okp-music-album-title { font-size: 28px; font-weight: 700; letter-spacing: -0.02em; }
        .okp-music-album-title.is-narrow { font-size: 22px; }
        .okp-music-album-artist { font-size: 16px; font-weight: 600; }
        .okp-music-album-summary { font-size: 12.5px; margin-bottom: 12px; }
        button.okp-music-play-album { min-height: 34px; padding: 2px 16px; border-radius: 9px; font-weight: 600; font-size: 13.5px; border: none; box-shadow: none; transition: background-color 140ms ease; }
        button.okp-music-back { padding: 4px 8px; margin: 12px 0 0 12px; border: none; border-radius: 8px; font-weight: 600; font-size: 13.5px; background: transparent; box-shadow: none; }
        .okp-music-tracks { padding: 0 18px 18px 18px; }
        button.okp-music-track { min-height: 46px; padding: 0 12px; border: none; border-radius: 9px; background: transparent; box-shadow: none; transition: background-color 140ms ease; }
        .okp-music-tracks.is-narrow button.okp-music-track { min-height: 45px; }
        .okp-music-track-number { font-size: 13px; min-width: 24px; font-feature-settings: 'tnum'; }
        .okp-music-track-title { font-size: 14.5px; font-weight: 500; }
        button.okp-music-track.is-current .okp-music-track-title { font-weight: 600; }
        .okp-music-track-duration { font-size: 13px; font-feature-settings: 'tnum'; }
        .okp-music-empty { padding: 40px 24px; }
        .okp-music-empty-badge { border-radius: 999px; }
        .is-light .okp-music-empty-badge { background: alpha(@okp_light_text, 0.055); border: 1px solid @okp_light_border_subtle; }
        .is-dark .okp-music-empty-badge { background: alpha(@okp_dark_text, 0.06); border: 1px solid @okp_dark_border_subtle; }
        .okp-music-empty-title { font-size: 17px; font-weight: 700; }
        .okp-music-empty-text { font-size: 13px; }

        .okp-now-column { margin-bottom: 8px; }
        .okp-now-art { border-radius: 14px; box-shadow: 0 12px 36px rgba(0, 0, 0, 0.32); margin-bottom: 24px; }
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
            min-width: 14px; min-height: 14px; margin: -5px; border-radius: 999px;
            background: #ffffff; box-shadow: 0 1px 4px rgba(0, 0, 0, 0.36); border: none;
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
        .okp-music-volume-readout { font-size: 12.5px; font-weight: 600; font-feature-settings: 'tnum'; }
        button.toggle.okp-music-queue-button { padding: 4px 10px; border: none; border-radius: 8px; font-weight: 600; font-size: 13px; background: transparent; box-shadow: none; transition: background-color 140ms ease; }
        .okp-music-queue-drawer { min-width: 316px; }
        .okp-music-queue-header { padding: 14px 14px 10px 16px; }
        .okp-music-queue-heading { font-size: 16px; font-weight: 700; }
        .okp-music-queue-subtitle { font-size: 12px; font-weight: 500; }
        .okp-music-queue-section { padding: 10px 14px 4px 14px; font-size: 11px; font-weight: 700; letter-spacing: 0.06em; }
        .okp-music-queue-list { padding: 0 8px 14px 8px; background: transparent; }
        .okp-music-queue-list row, .okp-music-queue-list > row:hover { background: transparent; padding: 0; }
        button.okp-music-queue-row { min-height: 38px; padding: 0 10px; border: none; border-radius: 8px; background: transparent; box-shadow: none; transition: background-color 140ms ease; }

        .is-dark .okp-music-detail-pane { border-left: 1px solid alpha(@okp_dark_border_subtle, 0.9); }
        .is-dark .okp-music-heading, .is-dark .okp-music-card-title, .is-dark .okp-music-album-title,
        .is-dark .okp-music-album-artist, .is-dark .okp-now-title, .is-dark .okp-music-bar-title,
        .is-dark .okp-music-track-title, .is-dark .okp-music-empty-title,
        .is-dark .okp-music-queue-heading { color: @okp_dark_text; }
        .is-dark .okp-music-card-byline, .is-dark .okp-music-album-summary, .is-dark .okp-music-track-number,
        .is-dark .okp-music-track-duration, .is-dark .okp-music-bar-artist, .is-dark .okp-music-time,
        .is-dark .okp-now-artist, .is-dark .okp-music-empty-text,
        .is-dark .okp-music-queue-subtitle, .is-dark .okp-music-queue-section { color: @okp_dark_text_muted; }
        .is-dark .okp-music-albums-toggle, .is-dark button.okp-music-back, .is-dark button.okp-music-show-album,
        .is-dark togglebutton.okp-music-queue-button,
        .is-dark button.toggle.okp-music-queue-button, .is-dark .okp-music-volume-readout, .is-dark button.okp-music-step,
        .is-dark button.okp-music-volume-button, .is-dark .okp-music-volume-icon { color: @okp_dark_text; }
        .is-dark button.toggle.okp-music-queue-button:checked { background: @okp_dark_selected; color: @okp_dark_accent; }
        .is-dark .okp-music-queue-drawer { background: @okp_dark_surface; border-left: 1px solid @okp_dark_border_subtle; }
        .is-dark .okp-music-queue-header { border-bottom: 1px solid @okp_dark_border_subtle; }
        .is-dark button.okp-music-queue-row:hover { background: alpha(@okp_dark_text, 0.06); }
        .is-dark button.okp-music-queue-row.is-played .okp-music-track-title { color: @okp_dark_text_muted; }
        .is-dark entry.okp-music-search, .is-dark .okp-music-search { background: alpha(@okp_dark_surface_raised, 0.75); color: @okp_dark_text; border: 1px solid @okp_dark_border_subtle; }
        .is-dark entry.okp-music-search:focus-within, .is-dark .okp-music-search:focus-within { border-color: @okp_dark_focus; }
        .is-dark .okp-music-card-cover { border: 1px solid alpha(@okp_dark_text, 0.10); box-shadow: 0 4px 14px rgba(0, 0, 0, 0.34); }
        .is-dark .okp-music-card.is-selected .okp-music-card-cover { box-shadow: 0 0 0 2px alpha(@okp_dark_accent, 0.70), 0 4px 14px rgba(0, 0, 0, 0.36); }
        .is-dark .okp-music-card.is-selected .okp-music-card-title { color: @okp_dark_accent; }
        .is-dark .okp-music-card.is-current .okp-music-card-title { color: @okp_dark_accent; }
        .is-dark .okp-music-hero-scrim { background: linear-gradient(to bottom, alpha(@okp_dark_canvas, 0.32), @okp_dark_canvas 100%); }
        .is-dark button.okp-music-play-album { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .is-dark button.okp-music-play-album:hover { background: shade(@okp_dark_accent, 0.90); }
        .is-dark button.okp-music-track:hover { background: alpha(@okp_dark_selected, 0.45); }
        .is-dark button.okp-music-track.is-current { background: @okp_dark_selected; }
        .is-dark button.okp-music-track.is-current .okp-music-track-title,
        .is-dark .okp-music-track-wave { color: @okp_dark_accent; }
        .is-dark .okp-music-tracks separator { background: alpha(@okp_dark_border_subtle, 0.8); }
        .is-dark .okp-music-bar { background: alpha(@okp_dark_canvas, 0.96); border-top: 1px solid @okp_dark_border_subtle; }
        .is-dark scale.okp-music-seek trough { background: alpha(@okp_dark_text_muted, 0.28); }
        .is-dark scale.okp-music-seek highlight { background: @okp_dark_accent; }
        .is-dark scale.okp-music-volume trough { background: alpha(@okp_dark_text_muted, 0.28); }
        .is-dark scale.okp-music-volume highlight { background: @okp_dark_accent; }
        .is-dark button.okp-music-play { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .is-dark button.okp-music-play:hover { background: shade(@okp_dark_accent, 0.90); }
        .is-dark button.okp-now-album-link { color: @okp_dark_link; }
        .is-dark .okp-now-page { background: radial-gradient(circle at 50% 42%, alpha(@okp_dark_surface_raised, 0.55), transparent 70%); }
        .is-dark button.okp-music-queue-row.is-current { background: @okp_dark_selected; }
        .is-dark button.okp-music-queue-row.is-current .okp-music-track-title { color: @okp_dark_accent; font-weight: 700; }

        .is-light .okp-music-detail-pane { border-left: 1px solid @okp_light_border_subtle; }
        .is-light .okp-music-heading, .is-light .okp-music-card-title, .is-light .okp-music-album-title,
        .is-light .okp-music-album-artist, .is-light .okp-now-title, .is-light .okp-music-bar-title,
        .is-light .okp-music-track-title, .is-light .okp-music-empty-title,
        .is-light .okp-music-queue-heading { color: @okp_light_text; }
        .is-light .okp-music-card-byline, .is-light .okp-music-album-summary, .is-light .okp-music-track-number,
        .is-light .okp-music-track-duration, .is-light .okp-music-bar-artist, .is-light .okp-music-time,
        .is-light .okp-now-artist, .is-light .okp-music-empty-text,
        .is-light .okp-music-queue-subtitle, .is-light .okp-music-queue-section { color: @okp_light_text_muted; }
        .is-light .okp-music-albums-toggle, .is-light button.okp-music-back, .is-light button.okp-music-show-album,
        .is-light togglebutton.okp-music-queue-button,
        .is-light button.toggle.okp-music-queue-button, .is-light .okp-music-volume-readout, .is-light button.okp-music-step,
        .is-light button.okp-music-volume-button, .is-light .okp-music-volume-icon { color: @okp_light_text; }
        .is-light button.toggle.okp-music-queue-button:checked { background: @okp_light_selected; color: @okp_light_link; }
        .is-light .okp-music-queue-drawer { background: @okp_light_surface; border-left: 1px solid @okp_light_border_subtle; }
        .is-light .okp-music-queue-header { border-bottom: 1px solid @okp_light_border_subtle; }
        .is-light button.okp-music-queue-row:hover { background: alpha(@okp_light_text, 0.05); }
        .is-light button.okp-music-queue-row.is-played .okp-music-track-title { color: @okp_light_text_muted; }
        .is-light entry.okp-music-search, .is-light .okp-music-search { background: @okp_light_surface_raised; color: @okp_light_text; border: 1px solid @okp_light_border_subtle; }
        .is-light entry.okp-music-search:focus-within, .is-light .okp-music-search:focus-within { border-color: @okp_light_focus; }
        .is-light .okp-music-card-cover { border: 1px solid alpha(@okp_light_text, 0.10); box-shadow: 0 3px 10px alpha(@okp_light_text, 0.10); }
        .is-light .okp-music-card.is-selected .okp-music-card-cover { box-shadow: 0 0 0 2px alpha(@okp_light_accent, 0.60), 0 4px 12px alpha(@okp_light_text, 0.10); }
        .is-light .okp-music-card.is-selected .okp-music-card-title { color: @okp_light_accent; }
        .is-light .okp-music-card.is-current .okp-music-card-title { color: @okp_light_accent; }
        .is-light button.okp-music-card-badge { background: @okp_light_accent; border-color: rgba(255, 255, 255, 0.24); }
        .is-light .okp-music-hero-scrim { background: linear-gradient(to bottom, alpha(@okp_light_canvas, 0.28), @okp_light_canvas 100%); }
        .is-light button.okp-music-play-album { background: @okp_light_accent; color: @okp_light_on_accent; }
        .is-light button.okp-music-play-album:hover { background: @okp_light_accent_hover; }
        .is-light button.okp-music-track:hover { background: alpha(@okp_light_selected, 0.6); }
        .is-light button.okp-music-track.is-current { background: @okp_light_selected; }
        .is-light button.okp-music-track.is-current .okp-music-track-title,
        .is-light .okp-music-track-wave { color: @okp_light_link; }
        .is-light .okp-music-tracks separator { background: @okp_light_border_subtle; }
        .is-light .okp-music-bar { background: alpha(@okp_light_surface, 0.97); border-top: 1px solid @okp_light_border_subtle; }
        .is-light scale.okp-music-seek trough { background: alpha(@okp_light_border, 0.30); }
        .is-light scale.okp-music-seek highlight { background: @okp_light_accent; }
        .is-light scale.okp-music-volume trough { background: alpha(@okp_light_border, 0.30); }
        .is-light scale.okp-music-volume highlight { background: @okp_light_accent; }
        .is-light scale.okp-music-seek slider, .is-light scale.okp-music-volume slider { border: 1px solid @okp_light_border_subtle; }
        .is-light button.okp-music-play { background: @okp_light_accent; color: @okp_light_on_accent; }
        .is-light button.okp-music-play:hover { background: @okp_light_accent_hover; }
        .is-light button.okp-now-album-link { color: @okp_light_accent; }
        .is-light .okp-now-page { background: radial-gradient(circle at 50% 42%, alpha(@okp_light_accent, 0.08), transparent 70%); }
        .is-light button.okp-music-queue-row.is-current { background: @okp_light_selected; }
        .is-light button.okp-music-queue-row.is-current .okp-music-track-title { color: @okp_light_link; font-weight: 700; }
";
