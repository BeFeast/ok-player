use super::*;

/// Room left for a panel or a dock. The display servers this shell targets do not all
/// publish a work area, so the shell reserves a strip rather than covering one.
pub(crate) const COMPANION_WORK_AREA_MARGIN: i32 = 48;
const COMPANION_RESIZE_EDGE: i32 = 7;
const COMPANION_RESIZE_CORNER: i32 = 12;

#[derive(Default)]
pub(crate) struct CompanionWindows {
    settings: CompanionWindowSlot,
    media_info: CompanionWindowSlot,
    shutting_down: bool,
}

#[derive(Default)]
struct CompanionWindowSlot {
    window: Option<gtk::Window>,
    restored_size: Option<window_fit::WindowSize>,
    pending_map_timing: Cell<Option<CompanionMapTiming>>,
}

#[derive(Clone, Copy)]
struct CompanionMapTiming {
    started: Instant,
    page: &'static str,
    warm: bool,
}

impl CompanionWindows {
    fn slot(&self, kind: CompanionWindowKind) -> &CompanionWindowSlot {
        match kind {
            CompanionWindowKind::Settings => &self.settings,
            CompanionWindowKind::MediaInfo => &self.media_info,
        }
    }

    fn slot_mut(&mut self, kind: CompanionWindowKind) -> &mut CompanionWindowSlot {
        match kind {
            CompanionWindowKind::Settings => &mut self.settings,
            CompanionWindowKind::MediaInfo => &mut self.media_info,
        }
    }
}

pub(crate) fn companion_window_name(kind: CompanionWindowKind) -> &'static str {
    match kind {
        CompanionWindowKind::Settings => "settings",
        CompanionWindowKind::MediaInfo => "media-info",
    }
}

pub(crate) fn present_existing_companion_window(
    state: &Rc<RefCell<PlayerState>>,
    kind: CompanionWindowKind,
) -> bool {
    let Some(window) = existing_companion_window(state, kind) else {
        return false;
    };

    window.present();
    if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
        eprintln!(
            "interaction: companion={} focus-existing",
            companion_window_name(kind)
        );
    }
    true
}

pub(crate) fn existing_companion_window(
    state: &Rc<RefCell<PlayerState>>,
    kind: CompanionWindowKind,
) -> Option<gtk::Window> {
    state.borrow().companion_windows.slot(kind).window.clone()
}

pub(crate) fn begin_companion_map_timing(
    state: &Rc<RefCell<PlayerState>>,
    kind: CompanionWindowKind,
    page: &'static str,
    started: Instant,
    warm: bool,
) {
    state
        .borrow()
        .companion_windows
        .slot(kind)
        .pending_map_timing
        .set(Some(CompanionMapTiming {
            started,
            page,
            warm,
        }));
}

/// The narrowest a Settings window can be tiled: the 440 px column the shell is designed
/// for, less the compositor's gaps.
pub(crate) const SETTINGS_NARROW_MIN_WIDTH: i32 = 360;

pub(crate) fn build_companion_window(
    parent: &gtk::ApplicationWindow,
    state: &Rc<RefCell<PlayerState>>,
    kind: CompanionWindowKind,
    title: &str,
) -> gtk::Window {
    let policy = companion_window_core::companion_window_policy(kind);
    let restored_size = state.borrow().companion_windows.slot(kind).restored_size;
    let work_area = companion_window_work_area(parent);
    let mut size = companion_window_core::companion_window_size(kind, restored_size, work_area);
    // Settings opens at the width the Audio page measures, so the first switch to Audio
    // does not grow and recenter it, but may be tiled as narrow as a phone-width column:
    // below 640 px its rail folds into a page picker.
    let (open_width, min_width) = if kind == CompanionWindowKind::Settings {
        (870, SETTINGS_NARROW_MIN_WIDTH)
    } else {
        (policy.minimum_size.width, policy.minimum_size.width)
    };
    let min_width = min_width.min(work_area.width);
    size.width = size.width.max(open_width.min(work_area.width));
    let application = parent
        .application()
        .expect("player window has an application");
    let window = gtk::Window::builder()
        .application(&application)
        .transient_for(parent)
        .title(title)
        .default_width(size.width)
        .default_height(size.height)
        .modal(policy.modal)
        .resizable(policy.resizable)
        .decorated(false)
        .build();
    window_frame::custom_title(&window);
    window.add_css_class("okp-companion-window");
    window.set_size_request(min_width, policy.minimum_size.height.min(work_area.height));

    let placed = Rc::new(Cell::new(false));
    let place_once = Rc::clone(&placed);
    window.connect_map(move |window| {
        if place_once.replace(true) {
            return;
        }
        // Read the size back rather than reusing the one requested above: a companion that
        // has measured its own content by now has already asked for the height it needs,
        // and placing it at the pre-content guess would undo that on X11.
        let (width, height) = window.default_size();
        let placed_size = companion_window_core::companion_window_size(
            kind,
            Some(window_fit::WindowSize { width, height }),
            work_area,
        );
        let position = window_fit::centered_position(placed_size, work_area);
        move_resize_player_window_on_x11(window, position, placed_size);
    });

    let map_state = Rc::clone(state);
    window.connect_map(move |_| {
        let timing = map_state
            .borrow()
            .companion_windows
            .slot(kind)
            .pending_map_timing
            .take();
        if let Some(timing) = timing {
            eprintln!(
                "okp-companion-map: kind={} page={} warm={} ms={}",
                companion_window_name(kind),
                timing.page,
                timing.warm,
                timing.started.elapsed().as_millis()
            );
        }
    });

    state.borrow_mut().companion_windows.slot_mut(kind).window = Some(window.clone());

    let close_state = Rc::clone(state);
    window.connect_close_request(move |window| {
        let shutting_down = close_state.borrow().companion_windows.shutting_down;
        if kind == CompanionWindowKind::Settings && !shutting_down {
            if presents_open_mpv_conf_question(&close_state) {
                return glib::Propagation::Stop;
            }
            let settings = window.downgrade();
            if asks_about_mpv_conf_edits(&close_state, move || {
                if let Some(settings) = settings.upgrade() {
                    settings.close();
                }
            }) {
                return glib::Propagation::Stop;
            }
        }
        let width = window.width();
        let height = window.height();
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!(
                "interaction: companion={} close-size={}x{}",
                companion_window_name(kind),
                width,
                height
            );
        }
        let retain = {
            let mut state = close_state.borrow_mut();
            let slot = state.companion_windows.slot_mut(kind);
            if width > 0 && height > 0 {
                slot.restored_size = Some(window_fit::WindowSize { width, height });
            }
            let retain = policy.retain_on_close && !shutting_down;
            if !retain {
                slot.window = None;
            }
            retain
        };
        if retain {
            window.set_visible(false);
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });

    if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
        eprintln!(
            "interaction: companion={} created modal={} resizable={} always-on-top={} parent-input={} size={}x{}",
            companion_window_name(kind),
            policy.modal,
            policy.resizable,
            policy.always_on_top,
            policy.parent_input_enabled,
            size.width,
            size.height
        );
    }

    window
}

pub(crate) fn close_companion_windows(state: &Rc<RefCell<PlayerState>>) {
    let windows = {
        let mut state = state.borrow_mut();
        state.companion_windows.shutting_down = true;
        [
            state.companion_windows.settings.window.take(),
            state.companion_windows.media_info.window.take(),
        ]
    };
    for window in windows.into_iter().flatten() {
        window.close();
    }
}

pub(crate) fn companion_window_work_area(parent: &impl IsA<gtk::Window>) -> window_fit::WindowRect {
    parent
        .as_ref()
        .surface()
        .and_then(|surface| surface.display().monitor_at_surface(&surface))
        .map(|monitor| companion_window_work_area_for_monitor(monitor.geometry()))
        .unwrap_or(window_fit::WindowRect {
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
        })
}

pub(crate) fn companion_window_work_area_for_monitor(
    geometry: gdk::Rectangle,
) -> window_fit::WindowRect {
    window_fit::WindowRect {
        x: geometry.x(),
        y: geometry.y(),
        width: geometry.width().max(1),
        height: settings_window_height_cap_for_monitor(geometry.height()),
    }
}

pub(crate) fn captionless_window_drag_layer(window: &gtk::Window) -> gtk::Box {
    let drag_layer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    drag_layer.add_css_class("okp-captionless-window-drag-layer");
    drag_layer.set_halign(gtk::Align::Fill);
    drag_layer.set_valign(gtk::Align::Start);
    drag_layer.set_can_target(true);
    drag_layer.set_height_request(CAPTIONLESS_DRAG_HEIGHT);
    connect_captionless_window_drag(&drag_layer, window);
    drag_layer
}

pub(crate) fn connect_captionless_window_drag(
    widget: &impl IsA<gtk::Widget>,
    window: &gtk::Window,
) {
    let root: gtk::Widget = widget.as_ref().clone();

    let drag = gtk::GestureDrag::new();
    drag.set_button(gdk::BUTTON_PRIMARY);
    let over_interactive = Rc::new(Cell::new(true));
    let moving = Rc::new(Cell::new(false));
    {
        let root = root.clone();
        let over_interactive = Rc::clone(&over_interactive);
        let moving = Rc::clone(&moving);
        drag.connect_drag_begin(move |_, x, y| {
            over_interactive.set(crate::window::window_drag_point_is_interactive(&root, x, y));
            moving.set(false);
        });
    }
    {
        let drag_window = window.clone();
        let over_interactive = Rc::clone(&over_interactive);
        let moving = Rc::clone(&moving);
        drag.connect_drag_update(move |gesture, offset_x, offset_y| {
            let context = video_click::WindowDragContext {
                fullscreen: drag_window.is_fullscreen(),
                maximized: drag_window.is_maximized(),
                over_interactive: over_interactive.get(),
                already_moving: moving.get(),
            };
            if video_click::window_drag_action(context, offset_x, offset_y)
                != video_click::WindowDragAction::BeginMove
            {
                return;
            }
            let Some(device) = gesture.current_event_device() else {
                return;
            };
            let Some(surface) = drag_window.surface() else {
                return;
            };
            let Ok(toplevel) = surface.downcast::<gdk::Toplevel>() else {
                return;
            };
            let (start_x, start_y) = gesture.start_point().unwrap_or((0.0, 0.0));
            let (x, y) = gesture
                .current_event()
                .and_then(|event| event.position())
                .unwrap_or((start_x + offset_x, start_y + offset_y));
            moving.set(true);
            toplevel.begin_move(
                &device,
                gesture.current_button() as i32,
                x,
                y,
                gesture.current_event_time(),
            );
        });
    }
    widget.add_controller(drag);

    let click = gtk::GestureClick::new();
    click.set_button(gdk::BUTTON_PRIMARY);
    let max_window = window.clone();
    click.connect_pressed(move |_, n_press, x, y| {
        if n_press != 2 || crate::window::window_drag_point_is_interactive(&root, x, y) {
            return;
        }
        if max_window.is_maximized() {
            max_window.unmaximize();
        } else {
            max_window.maximize();
        }
    });
    widget.add_controller(click);
}

pub(crate) fn add_companion_window_resize_zones(overlay: &gtk::Overlay, window: &gtk::Window) {
    window_frame::add_outline(overlay);
    for (edge, horizontal, vertical, width, height, cursor) in [
        (
            gdk::SurfaceEdge::North,
            gtk::Align::Fill,
            gtk::Align::Start,
            -1,
            COMPANION_RESIZE_EDGE,
            "n-resize",
        ),
        (
            gdk::SurfaceEdge::South,
            gtk::Align::Fill,
            gtk::Align::End,
            -1,
            COMPANION_RESIZE_EDGE,
            "s-resize",
        ),
        (
            gdk::SurfaceEdge::West,
            gtk::Align::Start,
            gtk::Align::Fill,
            COMPANION_RESIZE_EDGE,
            -1,
            "w-resize",
        ),
        (
            gdk::SurfaceEdge::East,
            gtk::Align::End,
            gtk::Align::Fill,
            COMPANION_RESIZE_EDGE,
            -1,
            "e-resize",
        ),
        (
            gdk::SurfaceEdge::NorthWest,
            gtk::Align::Start,
            gtk::Align::Start,
            COMPANION_RESIZE_CORNER,
            COMPANION_RESIZE_CORNER,
            "nw-resize",
        ),
        (
            gdk::SurfaceEdge::NorthEast,
            gtk::Align::End,
            gtk::Align::Start,
            COMPANION_RESIZE_CORNER,
            COMPANION_RESIZE_CORNER,
            "ne-resize",
        ),
        (
            gdk::SurfaceEdge::SouthWest,
            gtk::Align::Start,
            gtk::Align::End,
            COMPANION_RESIZE_CORNER,
            COMPANION_RESIZE_CORNER,
            "sw-resize",
        ),
        (
            gdk::SurfaceEdge::SouthEast,
            gtk::Align::End,
            gtk::Align::End,
            COMPANION_RESIZE_CORNER,
            COMPANION_RESIZE_CORNER,
            "se-resize",
        ),
    ] {
        let zone = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        zone.add_css_class("okp-companion-resize-zone");
        zone.set_halign(horizontal);
        zone.set_valign(vertical);
        zone.set_size_request(width, height);
        zone.set_can_target(true);
        zone.set_cursor_from_name(Some(cursor));
        connect_companion_window_resize(&zone, window, edge);
        window
            .bind_property("maximized", &zone, "visible")
            .invert_boolean()
            .sync_create()
            .build();
        overlay.add_overlay(&zone);
    }
}

fn connect_companion_window_resize(
    widget: &impl IsA<gtk::Widget>,
    window: &gtk::Window,
    edge: gdk::SurfaceEdge,
) {
    let gesture = gtk::GestureClick::new();
    gesture.set_button(gdk::BUTTON_PRIMARY);
    let resize_window = window.clone();
    gesture.connect_pressed(move |gesture, _, _, _| {
        if env::var_os("OKP_DEBUG_INTERACTIONS").is_some() {
            eprintln!("interaction: companion-resize edge={edge:?}");
        }
        let Some(device) = gesture.current_event_device() else {
            return;
        };
        let Some(surface) = resize_window.surface() else {
            return;
        };
        let Ok(toplevel) = surface.downcast::<gdk::Toplevel>() else {
            return;
        };
        // GDK expects surface coordinates, including the CSD shadow. The
        // gesture coordinates are relative to the individual grip instead.
        let Some((surface_x, surface_y)) =
            gesture.current_event().and_then(|event| event.position())
        else {
            return;
        };
        toplevel.begin_resize(
            edge,
            Some(&device),
            gesture.current_button() as i32,
            surface_x,
            surface_y,
            gesture.current_event_time(),
        );
    });
    widget.add_controller(gesture);
}
