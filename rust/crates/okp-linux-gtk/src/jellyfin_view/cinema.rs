//! The look of the Library: one screen that shows the chosen title, its words and its tracks beside
//! it, and walls that take their colour from the picture. Whatever the pointer rests on or the
//! keyboard reaches is on the screen; nothing else moves. Music can also be a shelf of covers.

use super::*;
use okp_core::library_shelves;

/// The pointer rests on a row for so long before the row is chosen.
const DWELL: Duration = Duration::from_millis(120);
/// The words of the server are asked for once the choice has settled.
const SETTLED: Duration = Duration::from_millis(220);
const FADE: u32 = 280;
/// A ribbon of this many minutes has the whole width of its row.
const LONG: f64 = 180.0;
const ROW_THUMB: i32 = 48;
const SLEEVE: i32 = 148;
/// From this width of the page beside the list of libraries the screen stands at the right.
const BESIDE_FROM: i32 = 640;

/// Where the screen stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stand {
    /// On top of the overview, and it rolls away with it.
    Page,
    /// At the right of a library.
    Beside,
    /// Over the rows of a narrow window.
    Above,
}

/// What the viewer picked for a title before it plays.
#[derive(Clone, Debug, Default, PartialEq)]
struct Tracks {
    /// The edition on the page, by id and by its state, when there is more than one or a track of it
    /// was picked.
    version: Option<(String, String)>,
    audio: Option<i64>,
    /// `-1`: none.
    subtitle: Option<i64>,
}

#[derive(Default)]
pub(super) struct Cinema {
    screen: gtk::Stack,
    /// What stands on the screen now: the key of a picture, or the name of a title.
    face: RefCell<String>,
    size: Cell<(i32, i32)>,
    /// The chosen title.
    entry: RefCell<Option<Value>>,
    /// Counts the choices: an answer to an earlier one is void.
    turn: Cell<u64>,
    dwell: Cell<u64>,
    pointer: Cell<(f64, f64)>,
    /// The title each page had on the screen.
    chosen_on: RefCell<HashMap<String, String>>,
    tracks: RefCell<HashMap<String, Tracks>>,
    wall: gtk::CssProvider,
    /// Titles that wait for a wide picture, and which request brings it.
    wide_queue: RefCell<std::collections::VecDeque<(String, &'static str)>>,
    fetching_wide: Cell<bool>,
    pub(super) lead: gtk::Button,
    lead_entry: RefCell<Option<Value>>,
}

/// Where the wide picture of a title is kept among the textures.
fn wide_key(id: &str) -> String {
    format!("wide:{id}")
}

fn video_of(entry: &Value) -> &Value {
    Some(&entry["video"])
        .filter(|video| video.is_object())
        .unwrap_or(entry)
}

fn is_album(entry: &Value) -> bool {
    entry["kind"] == "MusicAlbum"
}

/// The keys of the pictures of a title, the best for a wide screen first.
fn faces(entry: &Value) -> Vec<String> {
    let video = video_of(entry);
    let mut keys = Vec::new();
    if let Some(id) = video["id"].as_str().filter(|_| entry["folder"] != true) {
        if video["backdrop"] == true {
            keys.push(backdrop_key(id));
            keys.push(wide_key(id));
        }
        // The still of an episode and the frame of a home video are wide. The poster of a film is not.
        keys.push(id.to_owned());
    } else if let Some(id) = entry["id"].as_str().filter(|_| !is_album(entry)) {
        keys.push(wide_key(id)); // of a show or a season
    }
    keys.extend(entry_cover(entry).map(str::to_owned));
    keys
}

/// The picture of a card that lies.
fn card_face(entry: &Value) -> Option<String> {
    let video = video_of(entry);
    let id = video["id"].as_str();
    if entry["folder"] != true && video["backdrop"] == true {
        return id.map(wide_key);
    }
    if entry["folder"] != true
        && matches!(
            video["kind"].as_str(),
            Some("Episode" | "Video" | "MusicVideo")
        )
        && video["artwork"] == true
    {
        return id.map(str::to_owned);
    }
    entry_picture(entry).map(str::to_owned)
}

/// The colour a picture has as a whole. Its strong colours count more than its grey ones.
fn tone(texture: &gdk::Texture) -> [u8; 3] {
    let (width, height) = (texture.width() as usize, texture.height() as usize);
    if width == 0 || height == 0 {
        return [64, 64, 64];
    }
    let stride = width * 4;
    let mut pixels = vec![0_u8; stride * height];
    texture.download(&mut pixels, stride);
    let (mut sum, mut weight) = ([0.0_f64; 3], 0.0);
    let step = (width.max(height) / 48).max(1);
    for row in (0..height).step_by(step) {
        for column in (0..width).step_by(step) {
            let at = row * stride + column * 4;
            // Cairo's order: blue, green, red.
            let rgb = [pixels[at + 2], pixels[at + 1], pixels[at]].map(f64::from);
            let most = rgb.iter().copied().fold(0.0, f64::max);
            let least = rgb.iter().copied().fold(255.0, f64::min);
            let share = 8.0 + (most - least);
            for (total, part) in sum.iter_mut().zip(rgb) {
                *total += part * share;
            }
            weight += share;
        }
    }
    sum.map(|total| (total / weight).round() as u8)
}

/// The same hue as light on a dark wall, or as ink on a light one.
fn lit([red, green, blue]: [u8; 3], dark: bool) -> [u8; 3] {
    let rgb = [red, green, blue].map(|part| f64::from(part) / 255.0);
    let most = rgb.iter().copied().fold(0.0, f64::max);
    let least = rgb.iter().copied().fold(1.0, f64::min);
    let spread = most - least;
    let wanted = if dark { 0.78 } else { 0.36 };
    if spread < 0.03 {
        return [(wanted * 255.0) as u8; 3];
    }
    let strength = (spread * 1.6).min(0.5);
    rgb.map(|part| {
        let share = (part - least) / spread; // 0 for the weakest, 1 for the strongest
        ((wanted + (share - 0.5) * strength).clamp(0.0, 1.0) * 255.0) as u8
    })
}

fn plain(tone: [u8; 3]) -> gdk::Texture {
    let [red, green, blue] = tone;
    let bytes = glib::Bytes::from_owned(vec![red, green, blue, 255]);
    gdk::MemoryTexture::new(1, 1, gdk::MemoryFormat::R8g8b8a8, &bytes, 4).upcast()
}

fn clock_in(minutes: f64) -> Option<String> {
    let now = glib::DateTime::now_local().ok()?;
    let then = now.add_minutes(minutes.ceil() as i32).ok()?;
    then.format("%H:%M").ok().map(|time| time.to_string())
}

fn length_of(entry: &Value) -> f64 {
    let video = video_of(entry);
    video["duration"].as_f64().unwrap_or(0.0).max(0.0)
}

/// What is left of a title, in minutes. All of it when it was not begun.
fn minutes_left(entry: &Value) -> f64 {
    let place = entry_progress(entry).map_or(0.0, |_| entry_place(entry));
    (length_of(entry) - place).max(0.0) / 60.0
}

fn muted(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("okp-library-row-meta");
    label.set_xalign(0.0);
    label
}

/// A control with its name that opens a list with one press.
fn picker(
    name: &str,
    choices: &[String],
    selected: usize,
    chosen: impl Fn(usize) + 'static,
) -> gtk::Widget {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let label = muted(name);
    label.set_width_chars(9);
    row.append(&label);
    let names: Vec<&str> = choices.iter().map(String::as_str).collect();
    let list = gtk::DropDown::from_strings(&names);
    list.add_css_class("okp-library-track-picker");
    list.set_hexpand(true);
    // The button never widens the page; the list shows the whole names.
    let face = gtk::SignalListItemFactory::new();
    face.connect_setup(|_, item| {
        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        label.set_ellipsize(pango::EllipsizeMode::End);
        label.set_width_chars(8);
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(Some(&label));
        }
    });
    face.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let text = item.item().and_downcast::<gtk::StringObject>();
        let label = item.child().and_downcast::<gtk::Label>();
        if let (Some(text), Some(label)) = (text, label) {
            label.set_text(&text.string());
        }
    });
    let whole = gtk::SignalListItemFactory::new();
    whole.connect_setup(|_, item| {
        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(Some(&label));
        }
    });
    whole.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let text = item.item().and_downcast::<gtk::StringObject>();
        let label = item.child().and_downcast::<gtk::Label>();
        if let (Some(text), Some(label)) = (text, label) {
            label.set_text(&text.string());
        }
    });
    list.set_factory(Some(&face));
    list.set_list_factory(Some(&whole));
    list.set_selected(selected as u32);
    list.update_property(&[gtk::accessible::Property::Label(name)]);
    list.connect_selected_notify(move |list| chosen(list.selected() as usize));
    row.append(&list);
    row.upcast()
}

/// Names and values, one under the other. What has no value is not there.
fn facts_grid(facts: &[(String, String)]) -> gtk::Grid {
    let grid = gtk::Grid::new();
    grid.add_css_class("okp-library-facts");
    grid.set_column_spacing(10);
    grid.set_row_spacing(3);
    for (at, (name, value)) in facts.iter().enumerate() {
        let name = muted(name);
        name.set_width_chars(9);
        grid.attach(&name, 0, at as i32, 1, 1);
        let value = gtk::Label::new(Some(value));
        value.add_css_class("okp-library-fact");
        value.set_xalign(0.0);
        value.set_wrap(true);
        value.set_wrap_mode(pango::WrapMode::WordChar);
        value.set_selectable(true);
        value.set_focusable(false);
        value.set_hexpand(true);
        grid.attach(&value, 1, at as i32, 1, 1);
    }
    grid
}

pub(super) fn facts_of(row: &Value) -> Vec<(String, String)> {
    let facts = row["facts"].as_array().into_iter().flatten();
    let text = |fact: &Value, key: &str| fact[key].as_str().map(str::to_owned);
    facts
        .filter_map(|fact| Some((text(fact, "name")?, text(fact, "value")?)))
        .collect()
}

fn labels(rows: &Value) -> (Vec<i64>, Vec<String>) {
    let rows = rows.as_array().into_iter().flatten();
    rows.filter_map(|row| Some((row["index"].as_i64()?, row["label"].as_str()?.to_owned())))
        .unzip()
}

impl LibrarySurface {
    pub(super) fn wire_cinema(self: &Rc<Self>) {
        self.cinema.screen.add_css_class("okp-library-screen");
        self.cinema
            .screen
            .set_transition_type(gtk::StackTransitionType::Crossfade);
        self.cinema.screen.set_transition_duration(FADE);
        self.cinema.screen.set_hhomogeneous(false);
        self.cinema.screen.set_vhomogeneous(false);
        gtk::style_context_add_provider_for_display(
            &self.page.display(),
            &self.cinema.wall,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 20,
        );
        for shown in [true, false] {
            let me = Rc::downgrade(self);
            let light = move |_: &gtk::Box| {
                if let Some(me) = me.upgrade() {
                    me.light_window(shown);
                }
            };
            if shown {
                self.page.connect_map(light);
            } else {
                self.page.connect_unmap(light);
            }
        }
        let lead = &self.cinema.lead;
        lead.add_css_class("okp-library-lead-button");
        lead.set_has_frame(false);
        lead.set_visible(false);
        let me = Rc::downgrade(self);
        lead.connect_clicked(move |_| {
            let Some(me) = me.upgrade() else { return };
            let lead = me.cinema.lead_entry.borrow().clone();
            if let Some(lead) = lead
                && let EntryAction::Video(id) = entry_action(&lead, false)
            {
                me.open_from_folder(id, VideoStart::Resume(entry_place(&lead)));
            }
        });
    }

    // Where things stand.

    pub(super) fn stand(&self) -> Stand {
        let overview = self.model.borrow().path.is_empty();
        let filtered = !self.model.borrow().filter.trim().is_empty();
        let wide = match self.pages.width.get() {
            0 => !self.narrow.get(),
            width => !self.narrow.get() && width - self.side_width() >= BESIDE_FROM,
        };
        match (overview && !filtered, wide) {
            (true, _) => Stand::Page,
            (_, true) => Stand::Beside,
            _ => Stand::Above,
        }
    }

    pub(super) fn side_width(&self) -> i32 {
        if self.narrow.get() {
            SIDE_WIDTH_NARROW
        } else {
            SIDE_WIDTH
        }
    }

    /// The width of the page beside the list of libraries.
    fn room(&self) -> i32 {
        let width = match self.pages.width.get() {
            0 => 1280,
            width => width,
        };
        (width - self.side_width()).max(200)
    }

    fn list_width(&self) -> i32 {
        (self.room() * 36 / 100).clamp(320, 460)
    }

    pub(super) fn is_collection(&self) -> bool {
        self.is_music_page() && self.state.borrow().settings.music_as_collection()
    }

    pub(super) fn is_music_page(&self) -> bool {
        let model = self.model.borrow();
        matches!(&model.path[..], [library] if library.music) && !self.showing_computer.get()
    }

    /// Put the screen where it stands on this page.
    pub(super) fn lay_out_stage(&self) {
        let chosen = self.cinema.entry.borrow().is_some() && !self.showing_computer.get();
        let stand = self.stand();
        let on_page = self
            .details_box
            .parent()
            .is_some_and(|parent| parent == self.page_box);
        if (stand == Stand::Page) != on_page {
            if on_page {
                self.page_box.remove(&self.details_box);
                self.panel.set_child(Some(&self.details_box));
            } else {
                self.panel.set_child(gtk::Widget::NONE);
                self.page_box.prepend(&self.details_box);
            }
        }
        self.details_box.set_visible(chosen);
        let panel = chosen && stand != Stand::Page;
        self.panel.set_visible(panel);
        self.body.set_orientation(if stand == Stand::Above {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        });
        // Over the rows in a narrow window, and at their right otherwise.
        if stand == Stand::Above {
            self.body
                .reorder_child_after(&self.panel, gtk::Widget::NONE);
        } else {
            self.body
                .reorder_child_after(&self.panel, Some(&self.browse_stack));
        }
        let beside = panel && stand == Stand::Beside;
        let collection = self.is_collection();
        self.browse_stack.set_hexpand(!beside || collection);
        self.browse_stack.set_size_request(
            if beside && !collection {
                self.list_width()
            } else {
                -1
            },
            -1,
        );
        self.panel.set_hexpand(!(beside && collection));
        self.panel.set_vexpand(stand != Stand::Above);
        self.panel.set_size_request(
            if beside && collection { 360 } else { -1 },
            if stand == Stand::Above { 300 } else { -1 },
        );
        for (class, on) in [
            ("is-page", stand == Stand::Page),
            ("is-above", stand == Stand::Above),
            ("is-collection", collection),
        ] {
            if on {
                self.details_box.add_css_class(class);
                self.page.add_css_class(class);
            } else {
                self.details_box.remove_css_class(class);
                self.page.remove_css_class(class);
            }
        }
    }

    /// The size a picture of this shape has on the screen.
    fn screen_size(&self, shape: f64) -> (i32, i32) {
        let height = match self.page.height() {
            0 => 800,
            height => height,
        };
        let wide = shape >= 1.3;
        let (most_w, most_h) = match self.stand() {
            Stand::Page => (self.room() - 48, (height * 46 / 100).clamp(180, 560)),
            Stand::Beside if self.is_collection() => (312, 312),
            Stand::Beside => (
                self.room() - self.list_width() - 56,
                (height * 52 / 100).clamp(180, 620),
            ),
            Stand::Above => (self.room() - 24, 150),
        };
        let most_w = most_w.max(120);
        let shape = if wide { shape.clamp(1.5, 1.9) } else { shape };
        let width = f64::from(most_w).min(f64::from(most_h) * shape);
        (width as i32, (width / shape) as i32)
    }

    // The screen.

    /// Show the best picture there is of the chosen title, and ask for a better one.
    pub(super) fn refresh_screen(&self) {
        let Some(entry) = self.cinema.entry.borrow().clone() else {
            return;
        };
        let keys = faces(&entry);
        let found = {
            let model = self.model.borrow();
            let mut keys = keys.iter();
            keys.find_map(|key| Some((key.clone(), model.textures.get(key)?.clone())))
        };
        let (face, texture) = match found {
            Some((key, texture)) => (key, Some(texture)),
            None => (format!("title:{}", entry_title(&entry)), None),
        };
        let shape = texture.as_ref().map_or(1.778, |texture| {
            f64::from(texture.width()) / f64::from(texture.height().max(1))
        });
        let size = self.screen_size(shape);
        if *self.cinema.face.borrow() == face && self.cinema.size.get() == size {
            return;
        }
        self.cinema.face.replace(face);
        self.cinema.size.set(size);
        let screen = &self.cinema.screen;
        let child: gtk::Widget = match &texture {
            Some(texture) => {
                let picture = gtk::Picture::for_paintable(texture);
                picture.set_content_fit(gtk::ContentFit::Cover);
                picture.set_can_shrink(true);
                picture.upcast()
            }
            None => {
                let title = gtk::Label::new(Some(entry_title(&entry)));
                title.add_css_class("okp-library-screen-title");
                title.set_wrap(true);
                title.set_wrap_mode(pango::WrapMode::WordChar);
                title.set_justify(gtk::Justification::Center);
                title.set_lines(3);
                title.set_ellipsize(pango::EllipsizeMode::End);
                title.upcast()
            }
        };
        child.set_size_request(size.0, size.1);
        let before = screen.visible_child();
        screen.add_child(&child);
        screen.set_visible_child(&child);
        screen.set_halign(if self.stand() == Stand::Page {
            gtk::Align::Center
        } else {
            gtk::Align::Start
        });
        if let Some(before) = before {
            let screen = screen.downgrade();
            glib::timeout_add_local_once(Duration::from_millis(u64::from(FADE) + 60), move || {
                if let Some(screen) = screen.upgrade()
                    && before.parent().as_ref() == Some(screen.upcast_ref())
                {
                    screen.remove(&before);
                }
            });
        }
        self.paint(texture.as_ref().map(tone));
    }

    /// The walls, the light under the screen and every mark take the colour of the picture.
    fn paint(&self, tone: Option<[u8; 3]>) {
        let tone = tone.unwrap_or([92, 94, 98]);
        let css = |[red, green, blue]: [u8; 3]| format!("rgb({red},{green},{blue})");
        let (wall, dark, light) = (css(tone), css(lit(tone, true)), css(lit(tone, false)));
        self.cinema.wall.load_from_data(&format!(
            ".is-light .okp-library-page.is-lit, .okp-library-lit .is-light .okp-topbar, .okp-library-lit .is-light.okp-topbar {{ background-color: mix(#f3f3f1, {wall}, 0.16); }}\n\
             .is-dark .okp-library-page.is-lit, .okp-library-lit .is-dark .okp-topbar, .okp-library-lit .is-dark.okp-topbar {{ background-color: mix(#161514, {wall}, 0.17); }}\n\
             .is-lit .okp-library-stage {{ background-image: linear-gradient(to bottom, alpha({wall}, 0.34), alpha({wall}, 0) 420px); }}\n\
             .is-dark .okp-library-page.is-lit .okp-library-reel progress, .is-dark .is-lit .okp-library-mark {{ background-color: {dark}; background-image: none; }}\n\
             .is-light .okp-library-page.is-lit .okp-library-reel progress, .is-light .is-lit .okp-library-mark {{ background-color: {light}; background-image: none; }}\n\
             .is-dark .is-lit .okp-library-new {{ color: {dark}; }}\n\
             .okp-idle-canvas.is-light .is-lit button.okp-library-primary-btn {{ background: #1b1a19; color: #ffffff; }}\n\
             .okp-idle-canvas.is-dark .is-lit button.okp-library-primary-btn {{ background: #f5f3f0; color: #181716; }}\n\
             .is-light .is-lit .okp-library-row-thumb {{ background: alpha(#1b1a19, 0.08); border-color: transparent; }}\n\
             .is-dark .is-lit .okp-library-row-thumb {{ background: alpha(#f5f3f0, 0.09); border-color: transparent; }}\n\
             .is-light .is-lit .okp-library-new {{ color: {light}; }}\n\
             .is-dark .is-lit button.okp-library-side-row.is-selected, .is-dark .is-lit .is-chosen {{ box-shadow: inset 2px 0 0 0 {dark}; }}\n\
             .is-light .is-lit button.okp-library-side-row.is-selected, .is-light .is-lit .is-chosen {{ box-shadow: inset 2px 0 0 0 {light}; }}\n"
        ));
        self.page.add_css_class("is-lit");
        self.light_window(self.page.is_mapped());
    }

    /// The bar of the window stands on the same wall while the Library is shown.
    fn light_window(&self, on: bool) {
        let Some(window) = self.page.root().and_downcast::<gtk::Window>() else {
            return;
        };
        if on && self.page.has_css_class("is-lit") {
            window.add_css_class("okp-library-lit");
        } else {
            window.remove_css_class("okp-library-lit");
        }
    }

    /// A picture came. It may be the better one for the screen, or belong to a card that lies.
    pub(super) fn face_came(&self, id: &str) {
        let wanted = {
            let entry = self.cinema.entry.borrow();
            entry.as_ref().is_some_and(|entry| {
                let keys = faces(entry);
                keys.iter().any(|key| key == id)
            })
        };
        if wanted {
            self.refresh_screen();
        }
    }

    /// Ask for the pictures the chosen title needs for the screen.
    fn fetch_faces(&self, entry: &Value) {
        let video = video_of(entry);
        if let Some(id) = video["id"].as_str().filter(|_| entry["folder"] != true) {
            if video["backdrop"] == true {
                self.fetch_wide(id, "videothumbnail", true);
                self.request_backdrop(id);
            } else if video["artwork"] == true {
                self.fetch_artwork(vec![id.to_owned()]);
            }
        } else if let Some(id) = entry["id"].as_str().filter(|_| !is_album(entry)) {
            self.fetch_wide(id, "wide", true);
        }
        self.fetch_artwork(entry_cover(entry).map(str::to_owned).into_iter().collect());
        if let Some(id) = entry_without_picture(entry) {
            self.make_still_first(id);
        }
    }

    /// Ask for the wide picture of this title. They come one after another.
    fn fetch_wide(&self, id: &str, request: &'static str, first: bool) {
        {
            let mut model = self.model.borrow_mut();
            let key = wide_key(id);
            if model.textures.contains_key(&key) || !model.requested_art.insert(key) {
                return;
            }
            let mut queue = self.cinema.wide_queue.borrow_mut();
            if first {
                queue.push_front((id.to_owned(), request));
            } else {
                queue.push_back((id.to_owned(), request));
            }
        }
        self.fetch_next_wide();
    }

    fn fetch_next_wide(&self) {
        if self.cinema.fetching_wide.get() {
            return;
        }
        let next = self.cinema.wide_queue.borrow_mut().pop_front();
        let Some((id, request)) = next else {
            return;
        };
        self.cinema.fetching_wide.set(true);
        self.send(json!({"action":request,"id":id}), move |me, reply| {
            me.cinema.fetching_wide.set(false);
            let image = reply["images"].as_object();
            let image = image.and_then(|images| images.values().next()?.as_str());
            let texture = image
                .map(glib::base64_decode)
                .and_then(|bytes| gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok());
            if let Some(texture) = texture {
                let key = wide_key(&id);
                let textures = &mut me.model.borrow_mut().textures;
                textures.insert(key.clone(), texture.clone());
                let me = Rc::clone(me);
                glib::idle_add_local_once(move || me.apply_texture(&key, &texture));
            }
            me.fetch_next_wide();
        });
    }

    // Choosing.

    /// The title on the screen follows the pointer once it rests, and the focus at once.
    pub(super) fn follow_choice(&self, button: &gtk::Button, entry: &Value) {
        let motion = gtk::EventControllerMotion::new();
        let (me, card, row) = (self.me.borrow().clone(), button.downgrade(), entry.clone());
        let moved = move |motion: &gtk::EventControllerMotion| {
            let Some(me) = me.upgrade() else { return };
            // Rows that slide under a resting pointer do not choose themselves.
            let place = motion.current_event().and_then(|event| event.position());
            let place = place.unwrap_or_default();
            if me.cinema.pointer.replace(place) == place {
                return;
            }
            let same = me.pages.chosen.borrow().as_deref() == row["id"].as_str();
            let turn = me.cinema.dwell.get() + 1;
            me.cinema.dwell.set(turn);
            if same {
                return;
            }
            let (weak, card, row) = (Rc::downgrade(&me), card.clone(), row.clone());
            glib::timeout_add_local_once(DWELL, move || {
                if let (Some(me), Some(card)) = (weak.upgrade(), card.upgrade())
                    && me.cinema.dwell.get() == turn
                    && card.is_mapped()
                {
                    me.choose(&row, Some(&card), SETTLED);
                }
            });
        };
        motion.connect_motion(move |motion, _, _| moved(motion));
        let me = self.me.borrow().clone();
        motion.connect_leave(move |_| {
            if let Some(me) = me.upgrade() {
                me.cinema.dwell.set(me.cinema.dwell.get() + 1);
            }
        });
        button.add_controller(motion);
        let focus = gtk::EventControllerFocus::new();
        let (me, card, row) = (self.me.borrow().clone(), button.downgrade(), entry.clone());
        focus.connect_enter(move |_| {
            if let (Some(me), Some(card)) = (me.upgrade(), card.upgrade())
                && me.pages.chosen.borrow().as_deref() != row["id"].as_str()
            {
                me.choose(&row, Some(&card), SETTLED);
            }
        });
        button.add_controller(focus);
    }

    /// Put this title on the screen. Its words of the server are asked for after `wait`.
    pub(super) fn choose(&self, entry: &Value, card: Option<&gtk::Button>, wait: Duration) {
        let Some(id) = entry["id"].as_str() else {
            return;
        };
        if let Some(card) = card {
            self.choose_card(card);
        }
        let turn = self.cinema.turn.get() + 1;
        self.cinema.turn.set(turn);
        self.pages.chosen.replace(Some(id.to_owned()));
        let page = self.view_key();
        let chosen_on = &self.cinema.chosen_on;
        chosen_on.borrow_mut().insert(page, id.to_owned());
        self.cinema.entry.replace(Some(entry.clone()));
        self.lay_out_stage();
        self.panel.vadjustment().set_value(0.0);
        let parts = self.draw_words(entry);
        self.refresh_screen();
        self.show_lead();
        let (me, entry) = (self.me.borrow().clone(), entry.clone());
        let ask = move || {
            if let Some(me) = me.upgrade()
                && me.cinema.turn.get() == turn
            {
                me.fetch_faces(&entry);
                me.ask_words(&entry, parts, turn);
            }
        };
        if wait.is_zero() {
            ask();
        } else {
            glib::timeout_add_local_once(wait, ask);
        }
    }

    /// The page that is drawn has one of these rows on the screen: the one that was there, or the
    /// first. Called with every drawing, so what is chosen stays.
    pub(super) fn choose_on_page(&self, rows: &[Value]) {
        if self.showing_computer.get() {
            self.lay_out_stage();
            return;
        }
        let of = |id: &str| rows.iter().find(|row| row["id"] == *id);
        let chosen = self.pages.chosen.borrow().clone();
        let kept = self
            .cinema
            .chosen_on
            .borrow()
            .get(&self.view_key())
            .cloned();
        let stays = chosen.as_deref().and_then(of);
        if let Some(row) = stays {
            // A place that changed is told anew.
            let changed = self.cinema.entry.borrow().as_ref() != Some(row);
            if changed {
                self.choose(&row.clone(), None, SETTLED);
            } else {
                self.lay_out_stage();
                self.refresh_screen();
            }
            return;
        }
        let first = || {
            let mut shown = rows.iter();
            shown
                .find(|row| row["folder"] != true || is_album(row))
                .or(rows.first())
        };
        match kept.as_deref().and_then(of).or_else(first) {
            Some(row) => self.choose(&row.clone(), None, SETTLED),
            None => {
                self.clear_stage();
            }
        }
    }

    /// The words of the title stand elsewhere now.
    pub(super) fn stand_changed(&self) {
        let entry = self.cinema.entry.borrow().clone();
        if let Some(entry) = entry {
            self.choose(&entry, None, SETTLED);
        }
    }

    /// Nothing is on the screen. True when something was.
    pub(super) fn clear_stage(&self) -> bool {
        self.cinema.turn.set(self.cinema.turn.get() + 1);
        self.cinema.face.take();
        while let Some(child) = self.cinema.screen.first_child() {
            self.cinema.screen.remove(&child);
        }
        while let Some(child) = self.details_box.first_child() {
            self.details_box.remove(&child);
        }
        let was = self.cinema.entry.take().is_some();
        self.pages.chosen.take();
        self.page.remove_css_class("is-lit");
        self.light_window(false);
        self.lay_out_stage();
        was
    }

    pub(super) fn forget_cinema(&self) {
        self.cinema.chosen_on.borrow_mut().clear();
        self.cinema.tracks.borrow_mut().clear();
        self.cinema.wide_queue.borrow_mut().clear();
        self.cinema.lead_entry.take();
        self.show_lead();
        self.clear_stage();
    }

    /// The last film goes on with one press from every page. Where it is on the screen anyway the
    /// button there does that.
    pub(super) fn show_lead(&self) {
        let lead = {
            let model = self.model.borrow();
            let shelf = model.overview_shelves.iter().find(|shelf| shelf.leads);
            shelf.and_then(|shelf| shelf.rows.first()).cloned()
        };
        let button = &self.cinema.lead;
        if let Some(lead) = lead.as_ref().filter(|_| !self.narrow.get()) {
            let face = gtk::Box::new(gtk::Orientation::Horizontal, 9);
            face.append(&gtk::Image::from_icon_name(
                "okp-media-playback-start-symbolic",
            ));
            let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let name = gtk::Label::new(Some(entry_title(lead)));
            name.add_css_class("okp-library-row-title");
            name.set_xalign(0.0);
            name.set_width_chars(1);
            name.set_hexpand(true);
            name.set_ellipsize(pango::EllipsizeMode::End);
            text.append(&name);
            let why = muted(lead["why"].as_str().unwrap_or_default());
            why.set_ellipsize(pango::EllipsizeMode::End);
            text.append(&why);
            face.append(&text);
            button.set_child(Some(&face));
            button.set_tooltip_text(Some(&format!("Resume {}", entry_title(lead))));
        }
        let here = lead.as_ref().is_some_and(|lead| {
            self.pages.chosen.borrow().as_deref() == lead["id"].as_str()
                && !self.showing_computer.get()
        });
        button.set_visible(lead.is_some() && !here && !self.narrow.get());
        self.cinema.lead_entry.replace(lead);
    }

    // Words.

    /// Everything that is known without asking the server. The rest goes into the parts it returns.
    fn draw_words(&self, entry: &Value) -> Words {
        while let Some(child) = self.details_box.first_child() {
            self.details_box.remove(&child);
        }
        let stand = self.stand();
        self.details_box.append(&self.cinema.screen);
        let words = Words::new(stand);
        self.details_box.append(&words.whole);
        if stand == Stand::Page && self.pages.whole.get() {
            self.details_box.append(&words.extra);
        }
        let title = gtk::Label::new(Some(entry_title(entry)));
        title.add_css_class("okp-library-details-title");
        title.set_xalign(0.0);
        title.set_wrap(true);
        title.set_wrap_mode(pango::WrapMode::WordChar);
        title.set_lines(2);
        title.set_ellipsize(pango::EllipsizeMode::End);
        words.head.append(&title);
        words.meta.set_text(&self.meta_line(entry).join("  ·  "));
        words.head.append(&words.meta);
        let video = video_of(entry);
        let overview = entry["overview"]
            .as_str()
            .or_else(|| video["overview"].as_str())
            .unwrap_or("")
            .trim();
        if !overview.is_empty() {
            words.overview.set_text(overview);
            words.overview.set_visible(true);
        }
        match entry_action(entry, false) {
            EntryAction::Video(id) => self.draw_play(&words, entry, id),
            EntryAction::Open if is_album(entry) => {}
            EntryAction::Open => {
                let open = gtk::Button::with_label("Open");
                open.add_css_class("okp-library-primary-btn");
                open.set_has_frame(false);
                let (me, entry) = (self.me.borrow().clone(), entry.clone());
                open.connect_clicked(move |_| {
                    if let Some(me) = me.upgrade() {
                        me.open_folder(&entry);
                    }
                });
                words.actions.append(&open);
            }
            _ => {}
        }
        words.fold();
        words
    }

    fn meta_line(&self, entry: &Value) -> Vec<String> {
        let mut parts = Vec::new();
        if let Some(artists) = entry["artists"].as_array() {
            let names: Vec<&str> = artists.iter().filter_map(Value::as_str).collect();
            parts.extend((!names.is_empty()).then(|| names.join(", ")));
        }
        if let Some(label) = entry["episodeLabel"].as_str() {
            parts.push(label.to_owned());
            parts.extend(entry["video"]["title"].as_str().map(str::to_owned));
        }
        parts.extend(entry_year(entry).map(|year| year.to_string()));
        let length = length_of(entry).max(entry["duration"].as_f64().unwrap_or(0.0));
        parts.extend(library_runtime(length));
        if entry["folder"] == true && !is_album(entry) {
            parts.push(folder_caption(entry));
        }
        parts
    }

    fn draw_play(&self, words: &Words, entry: &Value, id: String) {
        let place = entry_progress(entry).map_or(0.0, |_| entry_place(entry));
        let text = if place > 1.0 {
            format!("Resume  {}", okp_core::music_library::format_clock(place))
        } else {
            "Play".to_owned()
        };
        let button = |label: &str, class: &str, start: VideoStart| {
            let button = gtk::Button::with_label(label);
            button.add_css_class(class);
            button.set_has_frame(false);
            let (me, id) = (self.me.borrow().clone(), id.clone());
            button.connect_clicked(move |_| {
                if let Some(me) = me.upgrade() {
                    me.open_from_folder(id.clone(), start);
                }
            });
            button
        };
        let play = button(&text, "okp-library-primary-btn", VideoStart::Resume(place));
        words.actions.append(&play);
        if place > 1.0 {
            words.actions.append(&button(
                "Play from beginning",
                "okp-library-secondary-btn",
                VideoStart::Beginning,
            ));
        }
        let left = minutes_left(entry);
        if left >= 1.0
            && let Some(end) = clock_in(left)
        {
            let ends = if place > 1.0 {
                let span = library_runtime(left * 60.0).unwrap_or_default();
                format!("{span} left, ends at {end}")
            } else {
                format!("Ends at {end}")
            };
            words.head.append(&muted(&ends));
        }
        if let Some(relatives) = self.panel_relatives(entry) {
            words.tracks.append(&relatives);
        }
    }

    /// Ask the server for the rest: tracks, technical data, people and chapters.
    fn ask_words(&self, entry: &Value, words: Words, turn: u64) {
        if is_album(entry) {
            self.ask_album(entry, words, turn);
            return;
        }
        let EntryAction::Video(id) = entry_action(entry, false) else {
            return;
        };
        let meta = self.meta_line(entry);
        let wanted = {
            let me = self.me.borrow().clone();
            move || me.upgrade().is_some_and(|me| me.cinema.turn.get() == turn)
        };
        let request = json!({"action":"details","id":id});
        self.send_while(request, wanted, move |me, reply| {
            if me.cinema.turn.get() != turn {
                return;
            }
            if let Some(versions) = reply["versions"].as_array().filter(|rows| !rows.is_empty()) {
                let several = reply["multiple"] == true;
                me.draw_tracks(&words, &id, Rc::new(versions.clone()), several);
            }
            if let Some(details) = reply.get("details").filter(|v| v.is_object()) {
                me.draw_details(&words, details, meta, &id);
            }
            words.fold();
        });
    }

    /// The edition, the sound and the subtitles of the title, and what its file is made of.
    fn draw_tracks(&self, words: &Words, id: &str, versions: Rc<Vec<Value>>, several: bool) {
        while let Some(child) = words.files.first_child() {
            words.files.remove(&child);
        }
        let text = |row: &Value, key: &str| row[key].as_str().unwrap_or_default().to_owned();
        let mut picked = {
            let tracks = self.cinema.tracks.borrow();
            tracks.get(id).cloned().unwrap_or_default()
        };
        let known = |version: &(String, String)| {
            let mut rows = versions.iter();
            rows.position(|row| row["id"] == *version.0 && row["revision"] == *version.1)
        };
        let at = picked.version.as_ref().and_then(known);
        if at.is_none() {
            picked = Tracks::default(); // the file has changed since
        }
        let kept = || versions.iter().position(|row| row["kept"] == true);
        let at = at.or_else(kept).unwrap_or(0);
        let version = &versions[at];
        let named = (text(version, "id"), text(version, "revision"));
        if several {
            // What the page shows is what plays.
            picked.version = Some(named.clone());
            let mut tracks = self.cinema.tracks.borrow_mut();
            tracks.insert(id.to_owned(), picked.clone());
        }
        let change = |make: fn(&mut Tracks, Option<i64>), values: Vec<Option<i64>>| {
            let (me, id) = (self.me.borrow().clone(), id.to_owned());
            let named = named.clone();
            move |at: usize| {
                let Some(me) = me.upgrade() else { return };
                let mut tracks = me.cinema.tracks.borrow_mut();
                let picked = tracks.entry(id.clone()).or_default();
                picked.version = Some(named.clone());
                make(picked, values.get(at).copied().flatten());
            }
        };
        if several {
            let names: Vec<String> = versions
                .iter()
                .map(
                    |row| match row["name"].as_str().filter(|name| !name.is_empty()) {
                        Some(name) => name.to_owned(),
                        None => text(row, "label"),
                    },
                )
                .collect();
            let (me, id) = (self.me.borrow().clone(), id.to_owned());
            let (parts, rows) = (words.clone(), Rc::clone(&versions));
            let control = picker("Version", &names, at, move |at| {
                let (Some(me), Some(row)) = (me.upgrade(), rows.get(at)) else {
                    return;
                };
                let text = |key: &str| row[key].as_str().unwrap_or_default().to_owned();
                let picked = Tracks {
                    version: Some((text("id"), text("revision"))),
                    ..Tracks::default()
                };
                me.cinema.tracks.borrow_mut().insert(id.clone(), picked);
                let (me, parts, id, rows) =
                    (Rc::clone(&me), parts.clone(), id.clone(), Rc::clone(&rows));
                // Not while the list that was pressed is still closing.
                glib::idle_add_local_once(move || me.draw_tracks(&parts, &id, rows, true));
            });
            words.files.append(&control);
        }
        let (sounds, names) = labels(&version["audio"]);
        if sounds.len() > 1 {
            let mut values = vec![None];
            values.extend(sounds.iter().copied().map(Some));
            let mut shown = vec!["Automatic".to_owned()];
            shown.extend(names);
            let at = values.iter().position(|v| *v == picked.audio).unwrap_or(0);
            let set = change(|tracks, index| tracks.audio = index, values);
            words.files.append(&picker("Audio", &shown, at, set));
        }
        let (subtitles, names) = labels(&version["subtitles"]);
        if !subtitles.is_empty() {
            let mut values = vec![None, Some(-1)];
            values.extend(subtitles.iter().copied().map(Some));
            let mut shown = vec!["Automatic".to_owned(), "Off".to_owned()];
            shown.extend(names);
            let at = values.iter().position(|v| *v == picked.subtitle);
            let set = change(|tracks, index| tracks.subtitle = index, values);
            words
                .files
                .append(&picker("Subtitles", &shown, at.unwrap_or(0), set));
        }
        while let Some(child) = words.facts.first_child() {
            words.facts.remove(&child);
        }
        let mut facts = facts_of(version);
        if facts.is_empty() {
            facts.push(("File".to_owned(), text(version, "label")));
        }
        words.facts.append(&facts_grid(&facts));
    }

    /// The edition and the tracks that were picked on the page, for the request that plays it.
    pub(super) fn picked_tracks(&self, id: &str) -> Option<Value> {
        let tracks = self.cinema.tracks.borrow();
        let picked = tracks.get(id)?;
        let (version, revision) = picked.version.as_ref()?;
        let mut choice = json!({"version":version});
        if picked.audio.is_some() || picked.subtitle.is_some() {
            let mut selection = json!({"revision":revision});
            if let Some(audio) = picked.audio {
                selection["audio"] = audio.into();
            }
            if let Some(subtitle) = picked.subtitle {
                selection["subtitle"] = subtitle.into();
            }
            choice["selection"] = selection;
        }
        Some(choice)
    }

    /// The songs of the album on the screen: each plays from itself on.
    fn ask_album(&self, entry: &Value, words: Words, turn: u64) {
        let library = entry["library"].as_str().map(str::to_owned).or_else(|| {
            let model = self.model.borrow();
            model.path.first().map(|library| library.root.clone())
        });
        let (Some(library), Some(album)) = (library, entry["id"].as_str().map(str::to_owned))
        else {
            return;
        };
        let me = self.me.borrow().clone();
        let (root, id) = (library.clone(), album.clone());
        self.load_music_album_tracks(library, album, move |tracks| {
            let (Some(me), Some(tracks)) = (me.upgrade(), tracks) else {
                return;
            };
            if me.cinema.turn.get() != turn || tracks.is_empty() {
                return;
            }
            let tracks = Rc::new(tracks);
            let play = {
                let (me, tracks) = (Rc::downgrade(&me), Rc::clone(&tracks));
                let (root, id) = (root.clone(), id.clone());
                Rc::new(move |from: usize, shuffle: bool| {
                    if let Some(me) = me.upgrade() {
                        me.play_remote_music_album(
                            root.clone(),
                            id.clone(),
                            tracks.to_vec(),
                            from,
                            shuffle,
                            false,
                        );
                    }
                })
            };
            for (label, class, shuffle) in [
                ("Play album", "okp-library-primary-btn", false),
                ("Shuffle", "okp-library-secondary-btn", true),
            ] {
                let button = gtk::Button::with_label(label);
                button.add_css_class(class);
                button.set_has_frame(false);
                let play = Rc::clone(&play);
                button.connect_clicked(move |_| play(0, shuffle));
                words.actions.append(&button);
            }
            // What all songs have in common is said once.
            let common: Vec<(String, String)> = tracks[0]
                .facts
                .iter()
                .filter(|fact| tracks.iter().all(|track| track.facts.contains(fact)))
                .cloned()
                .collect();
            if !common.is_empty() {
                words.facts.append(&facts_grid(&common));
            }
            let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
            for (at, track) in tracks.iter().enumerate() {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                let number = muted(&track.number.map(|n| n.to_string()).unwrap_or_default());
                number.set_width_chars(2);
                row.append(&number);
                let title = gtk::Label::new(Some(&track.title));
                title.add_css_class("okp-library-track-title");
                title.set_xalign(0.0);
                title.set_hexpand(true);
                title.set_width_chars(1);
                title.set_ellipsize(pango::EllipsizeMode::End);
                row.append(&title);
                let own: Vec<&str> = track
                    .facts
                    .iter()
                    .filter(|fact| !common.contains(fact))
                    .map(|(_, value)| value.as_str())
                    .collect();
                if !own.is_empty() {
                    row.append(&muted(&own.join(" · ")));
                }
                if let Some(length) = track.duration {
                    row.append(&muted(&okp_core::music_library::format_clock(length)));
                }
                let button = gtk::Button::new();
                button.add_css_class("okp-library-row");
                button.add_css_class("okp-library-song");
                button.set_has_frame(false);
                button.set_child(Some(&row));
                button.set_tooltip_text(Some(&track.title));
                let play = Rc::clone(&play);
                button.connect_clicked(move |_| play(at, false));
                list.append(&button);
            }
            words.extra.append(&list);
            words.fold();
        });
    }

    // Cards and rows.

    /// A row of the list: the picture, the name, how long it takes as a ribbon, and Play.
    pub(super) fn cinema_row(&self, entry: &Value) -> gtk::Widget {
        let action = entry_action(entry, false);
        let (_, _, glyph) = card_cover_size(entry);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let thumb = gtk::Overlay::new();
        thumb.add_css_class("okp-library-row-thumb");
        thumb.set_size_request(ROW_THUMB, ROW_THUMB);
        thumb.set_valign(gtk::Align::Center);
        thumb.set_overflow(gtk::Overflow::Hidden);
        let icon = gtk::Image::from_icon_name(glyph);
        icon.add_css_class("okp-library-cover-glyph");
        icon.set_pixel_size(18);
        thumb.set_child(Some(&icon));
        if let Some(id) = entry_picture(entry) {
            let picture = gtk::Picture::new();
            picture.set_size_request(ROW_THUMB, ROW_THUMB);
            picture.set_content_fit(gtk::ContentFit::Cover);
            picture.set_can_shrink(true);
            picture.set_widget_name(id);
            if let Some(texture) = self.model.borrow().textures.get(id) {
                picture.set_paintable(Some(texture));
                icon.set_visible(false);
            }
            thumb.add_overlay(&picture);
            thumb.set_measure_overlay(&picture, false);
        }
        row.append(&thumb);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 1);
        text.set_hexpand(true);
        text.set_valign(gtk::Align::Center);
        let title = gtk::Label::new(Some(entry_title(entry)));
        title.add_css_class("okp-library-row-title");
        title.set_xalign(0.0);
        title.set_width_chars(1);
        title.set_ellipsize(pango::EllipsizeMode::End);
        text.append(&title);
        let (meta, end) = row_words(entry, &action);
        if !meta.is_empty() {
            let meta = muted(&meta);
            meta.set_width_chars(1);
            meta.set_ellipsize(pango::EllipsizeMode::End);
            text.append(&meta);
        }
        let length = match is_album(entry) {
            true => entry["duration"].as_f64().unwrap_or(0.0),
            false => length_of(entry),
        };
        if length >= 60.0 {
            let reel = gtk::ProgressBar::new();
            reel.add_css_class("okp-library-reel");
            reel.set_halign(gtk::Align::Start);
            let share = (length / 60.0 / LONG).min(1.0);
            reel.set_size_request((share * f64::from(self.list_width() - 190)) as i32, -1);
            reel.set_fraction(entry_progress(entry).unwrap_or(0.0));
            text.append(&reel);
        }
        row.append(&text);
        let end = muted(&end);
        end.set_xalign(1.0);
        end.add_css_class("okp-library-row-end");
        row.append(&end);
        let button = gtk::Button::new();
        button.add_css_class("okp-library-row");
        button.set_has_frame(false);
        button.set_hexpand(true);
        button.set_child(Some(&row));
        if action == EntryAction::None {
            button.set_sensitive(false);
        }
        self.connect_entry(&button, entry.clone(), action.clone());
        self.follow_choice(&button, entry);
        self.with_play(button, entry)
    }

    /// A card that lies, for the overview.
    pub(super) fn wide_card(&self, entry: &Value, width: i32) -> gtk::Widget {
        let height = width * 9 / 16;
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let frame = gtk::Overlay::new();
        frame.add_css_class("okp-library-still");
        frame.set_overflow(gtk::Overflow::Hidden);
        frame.set_size_request(width, height);
        let base = gtk::Box::new(gtk::Orientation::Vertical, 0);
        base.set_size_request(width, height);
        let name = gtk::Label::new(Some(entry_title(entry)));
        name.add_css_class("okp-library-still-title");
        name.set_wrap(true);
        name.set_wrap_mode(pango::WrapMode::WordChar);
        name.set_lines(3);
        name.set_ellipsize(pango::EllipsizeMode::End);
        name.set_justify(gtk::Justification::Center);
        name.set_vexpand(true);
        base.append(&name);
        frame.set_child(Some(&base));
        if let Some(key) = card_face(entry) {
            let picture = gtk::Picture::new();
            picture.set_size_request(width, height);
            picture.set_can_shrink(true);
            // A cover of an album or a poster is shown whole.
            let upright = key == entry["id"].as_str().unwrap_or_default()
                && (is_album(entry) || video_of(entry)["kind"] == "Movie");
            picture.set_content_fit(if upright {
                gtk::ContentFit::Contain
            } else {
                gtk::ContentFit::Cover
            });
            picture.set_widget_name(&key);
            if let Some(texture) = self.model.borrow().textures.get(&key) {
                picture.set_paintable(Some(texture));
                name.set_visible(false);
            }
            frame.add_overlay(&picture);
            frame.set_measure_overlay(&picture, false);
            match key.strip_prefix("wide:") {
                Some(id) => self.fetch_wide(id, "videothumbnail", false),
                None if entry_cover(entry) == Some(&key) || video_of(entry)["artwork"] == true => {
                    self.fetch_artwork(vec![key]);
                }
                None => self.make_stills(vec![key]),
            }
        }
        let mark = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        mark.add_css_class("okp-library-mark");
        mark.set_valign(gtk::Align::End);
        frame.add_overlay(&mark);
        column.append(&frame);
        for (text, class) in [
            (entry_title(entry), "okp-library-card-title"),
            (entry["why"].as_str().unwrap_or(" "), "okp-library-row-meta"),
        ] {
            let label = gtk::Label::new(Some(text));
            label.add_css_class(class);
            label.set_xalign(0.0);
            label.set_width_chars(1);
            label.set_max_width_chars(1);
            label.set_hexpand(true);
            label.set_ellipsize(pango::EllipsizeMode::End);
            column.append(&label);
        }
        let button = gtk::Button::new();
        button.add_css_class("okp-library-wide-card");
        button.set_has_frame(false);
        button.set_halign(gtk::Align::Start);
        button.set_child(Some(&column));
        button.set_tooltip_text(Some(entry_title(entry)));
        self.connect_entry(&button, entry.clone(), entry_action(entry, false));
        self.follow_choice(&button, entry);
        let card = gtk::Overlay::new();
        card.set_halign(gtk::Align::Start);
        card.set_child(Some(&button));
        if let Some(play) = self.play_button(entry) {
            play.set_halign(gtk::Align::Start);
            play.set_valign(gtk::Align::Start);
            play.set_margin_start(width - 40);
            play.set_margin_top(height - 40);
            card.add_overlay(&play);
        }
        card.add_css_class("okp-library-holder");
        card.upcast()
    }

    /// An album as an edition on a shelf: its cover, and a spine as thick as it is long.
    pub(super) fn sleeve(&self, entry: &Value) -> gtk::Widget {
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let length = entry["duration"].as_f64().unwrap_or(0.0) / 60.0;
        let spine = match length as u64 {
            0..=19 => 5,
            20..=60 => 9,
            _ => 15,
        };
        let edition = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        edition.add_css_class("okp-library-sleeve");
        edition.set_overflow(gtk::Overflow::Hidden);
        edition.append(&self.entry_cover_widget(entry, SLEEVE, SLEEVE));
        let edge = gtk::Picture::new();
        edge.set_size_request(spine, SLEEVE);
        edge.set_can_shrink(true);
        edge.set_content_fit(gtk::ContentFit::Fill);
        if let Some(id) = entry_picture(entry) {
            edge.set_widget_name(&format!("spine:{id}"));
            if let Some(texture) = self.model.borrow().textures.get(id) {
                edge.set_paintable(Some(&plain(tone(texture))));
            }
        }
        edition.append(&edge);
        column.append(&edition);
        let artists = entry["artists"].as_array().into_iter().flatten();
        let artists: Vec<&str> = artists.filter_map(Value::as_str).collect();
        let under = match artists.is_empty() {
            true => folder_caption(entry),
            false => artists.join(", "),
        };
        for (text, class) in [
            (entry_title(entry), "okp-library-card-title"),
            (under.as_str(), "okp-library-row-meta"),
        ] {
            let label = gtk::Label::new(Some(text));
            label.add_css_class(class);
            label.set_xalign(0.0);
            label.set_width_chars(1);
            label.set_max_width_chars(1);
            label.set_hexpand(true);
            label.set_ellipsize(pango::EllipsizeMode::End);
            column.append(&label);
        }
        let button = gtk::Button::new();
        button.add_css_class("okp-library-edition");
        button.set_has_frame(false);
        button.set_halign(gtk::Align::Start);
        button.set_valign(gtk::Align::Start);
        button.set_child(Some(&column));
        button.set_tooltip_text(Some(entry_title(entry)));
        self.connect_entry(&button, entry.clone(), entry_action(entry, false));
        self.follow_choice(&button, entry);
        button.upcast()
    }

    /// The spines of this cover take its colour.
    pub(super) fn colour_spines(&self, id: &str, texture: &gdk::Texture) {
        if !self.is_collection() {
            return;
        }
        let name = format!("spine:{id}");
        let found = find_picture(self.shelves_box.upcast_ref(), &name)
            .or_else(|| find_picture(self.grid.upcast_ref(), &name));
        if let Some(edge) = found {
            edge.set_paintable(Some(&plain(tone(texture))));
        }
    }

    /// The button that plays a title without choosing it first: on with it, or from its start.
    fn play_button(&self, entry: &Value) -> Option<gtk::Button> {
        let begun = entry_progress(entry).map_or(0.0, |_| entry_place(entry));
        let action = entry_action(entry, false);
        let plays = matches!(action, EntryAction::Video(_)) || is_album(entry);
        if !plays {
            return None;
        }
        let button = gtk::Button::from_icon_name("okp-media-playback-start-symbolic");
        button.add_css_class("okp-library-resume");
        button.set_has_frame(false);
        let word = if begun > 1.0 { "Resume" } else { "Play" };
        let tip = format!("{word} {}", entry_title(entry));
        button.set_tooltip_text(Some(&tip));
        button.update_property(&[gtk::accessible::Property::Label(&tip)]);
        let (me, entry) = (self.me.borrow().clone(), entry.clone());
        button.connect_clicked(move |_| {
            let Some(me) = me.upgrade() else { return };
            match &action {
                EntryAction::Video(id) => {
                    me.open_from_folder(id.clone(), VideoStart::Resume(begun));
                }
                _ => me.play_album_entry(&entry),
            }
        });
        Some(button)
    }

    fn play_album_entry(&self, entry: &Value) {
        let open = self
            .model
            .borrow()
            .path
            .first()
            .map(|open| open.root.clone());
        let library = entry["library"].as_str().map(str::to_owned).or(open);
        let (Some(library), Some(album)) = (library, entry["id"].as_str().map(str::to_owned))
        else {
            return;
        };
        let me = self.me.borrow().clone();
        let (root, id) = (library.clone(), album.clone());
        self.load_music_album_tracks(library, album, move |tracks| {
            if let (Some(me), Some(tracks)) = (me.upgrade(), tracks) {
                me.play_remote_music_album(root, id, tracks, 0, false, false);
            }
        });
    }

    fn with_play(&self, button: gtk::Button, entry: &Value) -> gtk::Widget {
        let Some(play) = self.play_button(entry) else {
            return button.upcast();
        };
        play.set_halign(gtk::Align::End);
        play.set_valign(gtk::Align::Center);
        play.set_margin_end(10);
        let card = gtk::Overlay::new();
        card.add_css_class("okp-library-holder");
        card.set_child(Some(&button));
        card.add_overlay(&play);
        card.upcast()
    }

    /// When the longest title of a shelf would end.
    pub(super) fn ends_by(&self, title: &str, rows: &[Value]) -> Option<String> {
        if !matches!(
            title,
            "Finish what you started" | "Under 1 h 45 min" | "About two hours" | "A long evening"
        ) {
            return None;
        }
        let longest = rows.iter().map(minutes_left).fold(0.0, f64::max);
        let time = clock_in(longest).filter(|_| longest >= 1.0)?;
        Some(if rows.len() == 1 {
            format!("ends by {time}")
        } else {
            format!("all end by {time}")
        })
    }

    /// The width of a card of the overview when its rows stand side by side as `columns`.
    pub(super) fn wide_card_width(&self, columns: usize) -> i32 {
        let columns = columns.max(1) as i32;
        let margin = if self.narrow.get() { 24 } else { 48 };
        let gaps = (columns - 1) * 24;
        ((self.room() - margin - gaps) / columns).clamp(150, 420)
    }

    /// How many rows of the overview stand side by side.
    pub(super) fn overview_columns(&self, shelves: usize) -> usize {
        let fit = (self.room() - 48) / 210;
        if fit < shelves as i32 && fit < 3 {
            1
        } else {
            shelves.min(fit.max(1) as usize)
        }
    }

    pub(super) fn new_titles(&self) -> HashMap<String, usize> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let private = self.state.borrow().private_session;
        library_shelves::new_titles(&self.model.borrow().shelves.fresh, private, now)
    }
}

/// What stands under the name of a row, and what at its end.
fn row_words(entry: &Value, action: &EntryAction) -> (String, String) {
    let video = video_of(entry);
    if is_album(entry) {
        let artists = entry["artists"].as_array().into_iter().flatten();
        let artists: Vec<&str> = artists.filter_map(Value::as_str).collect();
        let length = entry["duration"].as_f64().and_then(library_runtime);
        return (artists.join(", "), length.unwrap_or_default());
    }
    if *action == EntryAction::Open {
        return (folder_caption(entry), String::new());
    }
    if *action == EntryAction::Photo {
        return ("Photo".to_owned(), String::new());
    }
    let mut meta = Vec::new();
    meta.extend(entry["episodeLabel"].as_str().map(str::to_owned));
    meta.extend(entry_year(entry).map(|year| year.to_string()));
    let rating = video["rating"].as_f64().filter(|rating| *rating > 0.0);
    meta.extend(rating.map(|rating| format!("★ {rating:.1}")));
    let length = library_runtime(length_of(entry));
    let end = match entry_progress(entry) {
        Some(_) => library_runtime(minutes_left(entry) * 60.0).map(|left| format!("{left} left")),
        None => length,
    };
    (meta.join(" · "), end.unwrap_or_default())
}

/// The places on the page that the words of a title go to.
#[derive(Clone)]
pub(super) struct Words {
    whole: gtk::Box,
    head: gtk::Box,
    meta: gtk::Label,
    actions: gtk::Box,
    /// What belongs to the title beyond it, as all episodes of its show.
    tracks: gtk::Box,
    files: gtk::Box,
    facts: gtk::Box,
    overview: gtk::Label,
    pub(super) extra: gtk::Box,
}

impl Words {
    /// A part without anything in it takes no room.
    fn fold(&self) {
        let parts = [
            &self.actions,
            &self.tracks,
            &self.files,
            &self.facts,
            &self.extra,
        ];
        for part in parts {
            part.set_visible(part.first_child().is_some());
        }
    }

    fn new(stand: Stand) -> Self {
        let column = |space: i32| gtk::Box::new(gtk::Orientation::Vertical, space);
        let meta = muted("");
        meta.set_wrap(true);
        let overview = gtk::Label::new(None);
        overview.add_css_class("okp-library-details-overview");
        overview.set_xalign(0.0);
        overview.set_wrap(true);
        overview.set_max_width_chars(72);
        overview.set_visible(false);
        overview.set_lines(if stand == Stand::Beside { 8 } else { 4 });
        overview.set_ellipsize(pango::EllipsizeMode::End);
        let words = Self {
            whole: gtk::Box::new(gtk::Orientation::Vertical, 14),
            head: column(4),
            meta,
            actions: gtk::Box::new(gtk::Orientation::Horizontal, 8),
            tracks: column(6),
            files: column(6),
            facts: column(6),
            overview,
            extra: column(14),
        };
        words.whole.add_css_class("okp-library-words");
        if stand == Stand::Page {
            // Under the wide screen: what it is at the left, what is said about it at the right.
            words.whole.set_orientation(gtk::Orientation::Horizontal);
            words.whole.set_spacing(40);
            words.whole.set_homogeneous(true);
            let (left, right) = (column(12), column(12));
            left.append(&words.head);
            left.append(&words.actions);
            left.append(&words.tracks);
            left.append(&words.files);
            right.append(&words.overview);
            right.append(&words.facts);
            words.whole.append(&left);
            words.whole.append(&right);
        } else {
            for part in [&words.head, &words.actions, &words.tracks, &words.files] {
                words.whole.append(part);
            }
            words.whole.append(&words.overview);
            words.whole.append(&words.facts);
            words.whole.append(&words.extra);
        }
        words
    }

    pub(super) fn show_meta(&self, parts: &[String]) {
        self.meta.set_text(&parts.join("  ·  "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_light_of_a_picture_keeps_its_hue_and_is_read_on_both_walls() {
        let red = [150, 40, 30];
        let (dark, light) = (lit(red, true), lit(red, false));
        for [r, g, b] in [dark, light] {
            assert!(r > g && g >= b, "still red: {r} {g} {b}");
        }
        let luma = |[r, g, b]: [u8; 3]| (u32::from(r) * 3 + u32::from(g) * 6 + u32::from(b)) / 10;
        assert!(luma(dark) > 140, "{dark:?}");
        assert!(luma(light) < 110, "{light:?}");
        assert_eq!(lit([80, 80, 80], true), [198; 3], "grey stays grey");
    }

    #[test]
    fn a_row_says_what_is_left_and_an_album_how_long_it_is() {
        let film = json!({"id":"f","title":"Film","year":2014,"folder":false,"video":{"id":"f",
            "kind":"Movie","duration":6000.0,"position":2400.0,"rating":8.04}});
        let action = entry_action(&film, false);
        let words = row_words(&film, &action);
        assert_eq!(words, ("2014 · ★ 8.0".into(), "1 h left".into()));
        let album = json!({"id":"a","title":"Album","kind":"MusicAlbum","folder":true,
            "artists":["One","Two"],"duration":2280.0});
        let action = entry_action(&album, false);
        assert_eq!(
            row_words(&album, &action),
            ("One, Two".into(), "38 min".into())
        );
    }

    #[test]
    fn the_screen_takes_the_widest_picture_of_a_title() {
        let film =
            json!({"id":"f","artwork":true,"video":{"id":"f","kind":"Movie","backdrop":true}});
        assert_eq!(faces(&film)[..2], ["backdrop:f", "wide:f"]);
        assert_eq!(card_face(&film).as_deref(), Some("wide:f"));
        // An episode goes by the cover of its show in a list, and by its own still on the screen.
        let episode =
            json!({"id":"e","cover":"s","video":{"id":"e","kind":"Episode","artwork":true}});
        assert_eq!(faces(&episode), ["e", "s"]);
        assert_eq!(card_face(&episode).as_deref(), Some("e"));
    }
}
