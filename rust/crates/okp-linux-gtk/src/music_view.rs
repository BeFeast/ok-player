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
pub(crate) const MUSIC_NARROW_WIDTH: i32 = 760;
const GRID_PANE_WIDTH: i32 = 440;
const GRID_PAD: i32 = 16;
const GRID_GAP: i32 = 14;
const HERO_COVER: i32 = 207;
const NARROW_HERO_COVER: i32 = 123;
const BAR_HEIGHT: i32 = 98;
const NAV_HEIGHT: i32 = 46;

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
    bar_volume_icon: gtk::Image,
    bar_volume_scale: gtk::Scale,
    bar_volume_label: gtk::Label,
    updating_volume: Rc<Cell<bool>>,
    bar_queue_label: gtk::Label,
    queue_list: gtk::ListBox,
    queue_popover: gtk::Popover,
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
    let picture = gtk::Picture::new();
    picture.set_content_fit(gtk::ContentFit::Cover);
    picture.set_size_request(size, size);
    match path.and_then(|path| cover_texture(path, size)) {
        Some(texture) => picture.set_paintable(Some(&texture)),
        None => frame.add_css_class("is-placeholder"),
    }
    frame.append(&picture);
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
    let scale = f64::from(size) / f64::from(width.min(height));
    let scaled_width = ((f64::from(width) * scale).round() as i32).max(size);
    let scaled_height = ((f64::from(height) * scale).round() as i32).max(size);
    let scaled = pixbuf.scale_simple(
        scaled_width,
        scaled_height,
        gtk::gdk_pixbuf::InterpType::Bilinear,
    )?;
    let cropped = scaled.new_subpixbuf(
        (scaled_width - size) / 2,
        (scaled_height - size) / 2,
        size,
        size,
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
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Search albums and artists"));
        search.add_css_class("okp-music-search");
        grid_pane.append(&search);
        let grid_scroller = gtk::ScrolledWindow::new();
        grid_scroller.add_css_class("okp-music-scroller");
        grid_scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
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
        let now_host = gtk::Box::new(gtk::Orientation::Vertical, 0);
        now_host.set_vexpand(true);
        now_host.set_hexpand(true);
        now_page.append(&now_host);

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
        bar_play.set_size_request(44, 44);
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
        let bar_volume_scale =
            gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
        bar_volume_scale.set_draw_value(false);
        bar_volume_scale.set_size_request(182, -1);
        bar_volume_scale.add_css_class("okp-music-volume");
        let bar_volume_label = label("100%", "okp-music-volume-readout");
        bar_volume_label.set_width_chars(4);
        bar_volume_label.set_xalign(1.0);
        let queue_button = gtk::MenuButton::new();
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
        let queue_popover = gtk::Popover::new();
        queue_popover.set_has_arrow(false);
        queue_popover.add_css_class("okp-music-queue-popover");
        let queue_scroller = gtk::ScrolledWindow::new();
        queue_scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
        queue_scroller.set_min_content_height(80);
        queue_scroller.set_max_content_height(360);
        queue_scroller.set_propagate_natural_height(true);
        let queue_list = gtk::ListBox::new();
        queue_list.add_css_class("okp-music-queue-list");
        queue_list.set_selection_mode(gtk::SelectionMode::None);
        queue_scroller.set_child(Some(&queue_list));
        queue_popover.set_child(Some(&queue_scroller));
        queue_button.set_popover(Some(&queue_popover));
        end.append(&bar_volume_icon);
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
            bar_volume_icon,
            bar_volume_scale,
            bar_volume_label,
            updating_volume: Rc::new(Cell::new(false)),
            bar_queue_label,
            queue_list,
            queue_popover,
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
            self.bar_volume_scale.connect_value_changed(move |scale| {
                if !me.updating_volume.get() {
                    crate::playback::set_volume_from_ui(&me.state, scale.value());
                }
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
        self.update();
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
            let path = state.current_file.clone()?;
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
        let PlaylistItem::Local(path) = parked.queue.list().current()?.clone() else {
            return None;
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

        let volume = {
            let state = self.state.borrow();
            state
                .mpv
                .as_ref()
                .and_then(|mpv| mpv.observed_playback_state().volume)
                .unwrap_or_else(|| state.settings.volume())
        };
        self.updating_volume.set(true);
        self.bar_volume_scale.set_value(volume.clamp(0.0, 100.0));
        self.updating_volume.set(false);
        self.bar_volume_label
            .set_text(&format!("{}%", volume.round() as i64));
        self.bar_volume_icon.set_icon_name(Some(if volume <= 0.0 {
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
        for (index, item) in items.iter().enumerate() {
            let title = match item {
                PlaylistItem::Local(path) => music_library::locate_track(&albums, path)
                    .map(|(album, i)| album.tracks[i].title.clone())
                    .unwrap_or_else(|| item.display_name()),
                PlaylistItem::Url(_) => item.display_name(),
            };
            let row = gtk::Button::new();
            row.set_has_frame(false);
            row.add_css_class("okp-music-queue-row");
            if Some(index) == current {
                row.add_css_class("is-current");
            }
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let number = gtk::Label::new(Some(&(index + 1).to_string()));
            number.set_width_chars(2);
            number.add_css_class("okp-music-track-number");
            content.append(&number);
            content.append(&label(&title, "okp-music-track-title"));
            row.set_child(Some(&content));
            let state = Rc::clone(&self.state);
            let popover = self.queue_popover.clone();
            row.connect_clicked(move |_| {
                popover.popdown();
                if !crate::music_lane::jump_music(&state, index) {
                    crate::music_lane::toggle_music(&state);
                }
            });
            self.queue_list.append(&row);
        }
        if items.is_empty() {
            self.queue_list
                .append(&label("Nothing queued", "okp-music-empty-text"));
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

        // Narrow: one pane. The album shows unless the user went back to the grid.
        let show_grid = !narrow || self.narrow_shows_grid.get() || selected.is_none();
        let show_detail = !narrow || !show_grid;
        self.grid_pane.set_visible(show_grid);
        self.detail_pane.set_visible(show_detail);
        let pane_width = if narrow { width } else { GRID_PANE_WIDTH };
        self.grid_pane
            .set_size_request(if narrow { -1 } else { GRID_PANE_WIDTH }, -1);
        self.grid_pane.set_hexpand(narrow);
        let pad = if narrow { 20 } else { GRID_PAD };
        let columns = 2;
        let card = (pane_width - 2 * pad - GRID_GAP * (columns - 1)) / columns;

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
        };
        if show_detail && self.detail_key.borrow().as_ref() != Some(&detail_key) {
            *self.detail_key.borrow_mut() = Some(detail_key);
            self.build_detail(selected.as_ref(), current.as_deref(), narrow, width);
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
            let empty = gtk::Box::new(gtk::Orientation::Vertical, 6);
            empty.add_css_class("okp-music-empty");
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
            empty.append(&label(title, "okp-music-empty-title"));
            let body = label(&body, "okp-music-empty-text");
            body.set_wrap(true);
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
        overlay.set_child(Some(&cover));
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
        let select = gtk::Button::new();
        select.set_has_frame(false);
        select.add_css_class("okp-music-card-button");
        select.set_child(Some(&overlay));
        card.append(&select);
        let title = label(&album.title, "okp-music-card-title");
        title.set_max_width_chars(1);
        title.set_size_request(size, -1);
        card.append(&title);
        let byline = label(&album.byline(), "okp-music-card-byline");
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
        width: i32,
    ) {
        clear_box(&self.detail_host);
        let Some(album) = album else {
            return;
        };
        let hero_height = if narrow { 190 } else { 248 };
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
            if narrow && index > 0 {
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
                wave.set_draw_func(|area, cr, width, height| {
                    let color = area.color();
                    cr.set_source_rgba(
                        f64::from(color.red()),
                        f64::from(color.green()),
                        f64::from(color.blue()),
                        f64::from(color.alpha()),
                    );
                    let bars = [0.35, 0.7, 1.0, 0.55, 0.85, 0.4];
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
        let art = (width - 92).min(content_height - 176).max(120);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.add_css_class("okp-now-column");
        column.set_halign(gtk::Align::Center);
        column.set_valign(gtk::Align::Center);
        column.set_vexpand(true);
        let Some(now) = now else {
            column.append(&label("Nothing playing", "okp-now-title"));
            let hint = label(
                "Choose an album in Music to start listening",
                "okp-now-artist",
            );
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
        button.okp-music-card-button { padding: 0; border-radius: 10px; background: none; box-shadow: none; }
        .okp-music-card-cover { border-radius: 8px; }
        .okp-music-card.is-selected .okp-music-card-cover { outline-width: 2px; outline-style: solid; outline-offset: 2px; }
        .okp-music-card-title { font-size: 16px; font-weight: 700; margin-top: 6px; }
        .okp-music-card-byline { font-size: 13px; }
        button.okp-music-card-badge {
            min-width: 34px; min-height: 34px; padding: 0; border-radius: 999px;
            background: rgba(0, 0, 0, 0.62); color: #ffffff; border: 1.5px solid rgba(255, 255, 255, 0.85);
        }
        .okp-music-hero-scrim { }
        .okp-music-hero-backdrop { opacity: 0.20; }
        .okp-music-hero-row { margin: 22px 22px 18px 22px; }
        .okp-music-hero-cover { border-radius: 6px; box-shadow: 0 6px 18px rgba(0, 0, 0, 0.35); }
        .okp-music-album-title { font-size: 34px; font-weight: 800; }
        .okp-music-album-title.is-narrow { font-size: 22px; }
        .okp-music-album-artist { font-size: 18px; font-weight: 700; }
        .okp-music-album-summary { font-size: 13px; margin-bottom: 12px; }
        button.okp-music-play-album { min-height: 32px; padding: 2px 16px; border-radius: 8px; font-weight: 700; font-size: 14px; border: none; box-shadow: none; }
        button.okp-music-back { padding: 4px 6px; margin: 14px 0 0 14px; font-weight: 650; font-size: 14px; background: none; box-shadow: none; }
        .okp-music-tracks { padding: 0 18px 18px 18px; }
        button.okp-music-track { min-height: 48px; padding: 0 12px; border-radius: 8px; background: none; box-shadow: none; }
        .okp-music-tracks.is-narrow button.okp-music-track { min-height: 47px; }
        .okp-music-track-number { font-size: 14px; min-width: 22px; }
        .okp-music-track-title { font-size: 15px; font-weight: 500; }
        button.okp-music-track.is-current .okp-music-track-title { font-weight: 700; }
        .okp-music-track-duration { font-size: 14px; }
        .okp-music-empty { padding: 40px 8px; }
        .okp-music-empty-title { font-size: 17px; font-weight: 700; }
        .okp-music-empty-text { font-size: 13px; }

        .okp-now-column { margin-bottom: 8px; }
        .okp-now-art { border-radius: 8px; box-shadow: 0 10px 34px rgba(0, 0, 0, 0.42); margin-bottom: 26px; }
        .okp-now-title { font-size: 30px; font-weight: 800; margin-bottom: 10px; }
        .okp-now-artist { font-size: 15px; margin-bottom: 6px; }
        button.okp-now-album-link { padding: 2px 6px; font-size: 13px; background: none; box-shadow: none; }

        .okp-music-bar { padding: 12px 22px 8px 22px; }
        .okp-music-bar.is-narrow { padding: 10px 10px 8px 10px; }
        .okp-music-time { font-size: 11.5px; min-width: 28px; }
        scale.okp-music-seek, scale.okp-music-volume { padding: 4px 0; }
        scale.okp-music-seek trough, scale.okp-music-volume trough { min-height: 4px; border-radius: 999px; }
        scale.okp-music-seek highlight, scale.okp-music-volume highlight { min-height: 4px; border-radius: 999px; }
        scale.okp-music-seek slider, scale.okp-music-volume slider {
            min-width: 16px; min-height: 16px; margin: -7px; border-radius: 999px;
            background: #ffffff; box-shadow: 0 1px 3px rgba(0, 0, 0, 0.35); border: none;
        }
        button.okp-music-now-button, button.okp-music-show-album { padding: 0; background: none; box-shadow: none; }
        button.okp-music-show-album { font-size: 13px; padding: 2px 4px; }
        .okp-music-bar-thumb { border-radius: 4px; }
        .okp-music-bar-title { font-size: 15px; font-weight: 700; }
        .okp-music-bar-artist { font-size: 13px; }
        button.okp-music-play { min-width: 44px; min-height: 44px; padding: 0; border-radius: 999px; border: none; box-shadow: none; }
        button.okp-music-step { min-width: 32px; min-height: 32px; padding: 0; border-radius: 999px; background: none; box-shadow: none; }
        .okp-music-volume-readout { font-size: 13px; font-weight: 600; }
        menubutton.okp-music-queue-button > button { padding: 2px 4px; font-weight: 700; font-size: 13.5px; background: none; box-shadow: none; }
        button.okp-music-queue-row { min-height: 36px; padding: 0 10px; border-radius: 6px; background: none; box-shadow: none; min-width: 260px; }

        .is-dark .okp-music-detail-pane { border-left: 1px solid alpha(@okp_dark_border_subtle, 0.9); }
        .is-dark .okp-music-heading, .is-dark .okp-music-card-title, .is-dark .okp-music-album-title,
        .is-dark .okp-music-album-artist, .is-dark .okp-now-title, .is-dark .okp-music-bar-title,
        .is-dark .okp-music-track-title, .is-dark .okp-music-empty-title { color: @okp_dark_text; }
        .is-dark .okp-music-card-byline, .is-dark .okp-music-album-summary, .is-dark .okp-music-track-number,
        .is-dark .okp-music-track-duration, .is-dark .okp-music-bar-artist, .is-dark .okp-music-time,
        .is-dark .okp-now-artist, .is-dark .okp-music-empty-text { color: @okp_dark_text_muted; }
        .is-dark .okp-music-albums-toggle, .is-dark button.okp-music-back, .is-dark button.okp-music-show-album,
        .is-dark menubutton.okp-music-queue-button > button, .is-dark .okp-music-volume-readout, .is-dark button.okp-music-step,
        .is-dark .okp-music-volume-icon { color: @okp_dark_text; }
        .is-dark entry.okp-music-search, .is-dark .okp-music-search { background: alpha(@okp_dark_surface_raised, 0.75); color: @okp_dark_text; border: 1px solid @okp_dark_border_subtle; }
        .is-dark .okp-music-card.is-selected .okp-music-card-cover { outline-color: @okp_dark_accent; }
        .is-dark .okp-music-card.is-current .okp-music-card-title { color: @okp_dark_text; }
        .is-dark .okp-music-hero-scrim { background: linear-gradient(to bottom, alpha(@okp_dark_canvas, 0.35), alpha(@okp_dark_canvas, 0.82)); }
        .is-dark button.okp-music-play-album { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .is-dark button.okp-music-track:hover { background: alpha(@okp_dark_selected, 0.45); }
        .is-dark button.okp-music-track.is-current { background: @okp_dark_selected; }
        .is-dark button.okp-music-track.is-current .okp-music-track-title { color: @okp_dark_accent; }
        .is-dark .okp-music-track-wave { color: @okp_dark_text_muted; }
        .is-dark .okp-music-tracks separator { background: alpha(@okp_dark_border_subtle, 0.8); }
        .is-dark .okp-music-bar { background: alpha(@okp_dark_canvas, 0.96); border-top: 1px solid @okp_dark_border_subtle; }
        .is-dark scale.okp-music-seek trough { background: alpha(@okp_dark_text_muted, 0.28); }
        .is-dark scale.okp-music-seek highlight { background: alpha(@okp_dark_text_muted, 0.75); }
        .is-dark scale.okp-music-volume trough { background: alpha(@okp_dark_text_muted, 0.28); }
        .is-dark scale.okp-music-volume highlight { background: #4f7bf2; }
        .is-dark button.okp-music-play { background: @okp_dark_accent; color: @okp_dark_on_accent; }
        .is-dark button.okp-now-album-link { color: @okp_dark_link; }
        .is-dark .okp-now-page { background: radial-gradient(circle at 50% 42%, alpha(@okp_dark_surface_raised, 0.55), transparent 70%); }
        .is-dark button.okp-music-queue-row.is-current .okp-music-track-title { color: @okp_dark_accent; }

        .is-light .okp-music-detail-pane { border-left: 1px solid @okp_light_border_subtle; }
        .is-light .okp-music-heading, .is-light .okp-music-card-title, .is-light .okp-music-album-title,
        .is-light .okp-music-album-artist, .is-light .okp-now-title, .is-light .okp-music-bar-title,
        .is-light .okp-music-track-title, .is-light .okp-music-empty-title { color: @okp_light_text; }
        .is-light .okp-music-card-byline, .is-light .okp-music-album-summary, .is-light .okp-music-track-number,
        .is-light .okp-music-track-duration, .is-light .okp-music-bar-artist, .is-light .okp-music-time,
        .is-light .okp-now-artist, .is-light .okp-music-empty-text { color: @okp_light_text_muted; }
        .is-light .okp-music-albums-toggle, .is-light button.okp-music-back, .is-light button.okp-music-show-album,
        .is-light menubutton.okp-music-queue-button > button, .is-light .okp-music-volume-readout, .is-light button.okp-music-step,
        .is-light .okp-music-volume-icon { color: @okp_light_text; }
        .is-light entry.okp-music-search, .is-light .okp-music-search { background: @okp_light_surface_raised; color: @okp_light_text; border: 1px solid @okp_light_border_subtle; }
        .is-light .okp-music-card.is-selected .okp-music-card-cover { outline-color: @okp_light_accent; }
        .is-light .okp-music-card.is-current .okp-music-card-title { color: @okp_light_accent; }
        .is-light button.okp-music-card-badge { background: @okp_light_accent; border-color: rgba(255, 255, 255, 0.9); }
        .is-light .okp-music-hero-scrim { background: linear-gradient(to bottom, alpha(@okp_light_canvas, 0.30), alpha(@okp_light_canvas, 0.86)); }
        .is-light button.okp-music-play-album { background: @okp_light_accent; color: @okp_light_on_accent; }
        .is-light button.okp-music-track:hover { background: alpha(@okp_light_selected, 0.6); }
        .is-light button.okp-music-track.is-current { background: @okp_light_selected; }
        .is-light button.okp-music-track.is-current .okp-music-track-title { color: @okp_light_accent; }
        .is-light .okp-music-track-wave { color: @okp_light_text_muted; }
        .is-light .okp-music-tracks separator { background: @okp_light_border_subtle; }
        .is-light .okp-music-bar { background: alpha(@okp_light_surface, 0.97); border-top: 1px solid @okp_light_border_subtle; }
        .is-light scale.okp-music-seek trough { background: alpha(@okp_light_border, 0.30); }
        .is-light scale.okp-music-seek highlight { background: alpha(@okp_light_border, 0.80); }
        .is-light scale.okp-music-volume trough { background: alpha(@okp_light_border, 0.30); }
        .is-light scale.okp-music-volume highlight { background: @okp_light_accent; }
        .is-light scale.okp-music-seek slider, .is-light scale.okp-music-volume slider { border: 1px solid @okp_light_border_subtle; }
        .is-light button.okp-music-play { background: @okp_light_accent; color: @okp_light_on_accent; }
        .is-light button.okp-now-album-link { color: @okp_light_accent; }
        .is-light button.okp-music-queue-row.is-current .okp-music-track-title { color: @okp_light_accent; }
";
